//! ratatui-kit 全屏 TUI 入口——事件循环和渲染。
//!
//! 这是 kit 总线：替代旧的 main_loop，走完全不同的运行栈——
//! AcpNotification → AcpEventData（kit notifier）→ BridgeState（acp_bridge）
//! → Atom 写入（acp_events）→ ratatui-kit 组件 use_store 重渲染。
//! 用户提交则反向：InputArea → SUBMIT_TX → submit_consumer → acp_client.prompt()。
//! 服务快照：service_snapshot task → SERVICE_SNAPSHOT / THREAD_LIST / CRON_JOBS atoms。

use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::app::service_registry::ProcessResourceMonitor;
use crate::kit::acp_notifier::BridgeSink;
use crate::kit::acp_types::AcpEventWithEpoch;
use crate::kit::app_shell::AppShell;
use crate::kit::ask_user_action::AskUserResponseAction;
use crate::kit::atoms;
use crate::kit::hitl_response::HitlResponseAction;
use crate::kit::input_history;

use crate::kit::service_snapshot::SnapshotSource;

use crate::kit::submit_request::SubmitRequest;
use crate::kit::thread_load_consumer::ThreadLoadDispatcher;

use crate::launch::{TuiLaunchOptions, teardown_app};
use ratatui_kit::crossterm::event::DisableBracketedPaste;
use ratatui_kit::crossterm::event::DisableMouseCapture;
use ratatui_kit::crossterm::event::EnableBracketedPaste;
use ratatui_kit::crossterm::event::EnableFocusChange;
use ratatui_kit::crossterm::event::EnableMouseCapture;
use ratatui_kit::crossterm::execute;
use ratatui_kit::prelude::*;

/// 动画心跳的输入。`loading` 单独不够：spinner 滚出视口时重绘纯浪费。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct AnimationGate {
    pub loading: bool,
    /// MessageArea 本帧确认 footer spinner（loading 行）在视口内。
    pub footer_visible: bool,
    /// SubAgentDetail 面板正在显示 running 子代理动画。
    pub subagent_detail_visible: bool,
    /// Plugin Discover 搜索框光标闪烁在屏。
    pub plugin_search_cursor_visible: bool,
}

/// 是否需要在当前 100ms 帧唤醒整树重绘。纯函数，由心跳任务提供状态。
pub(crate) fn should_tick_animation(gate: AnimationGate) -> bool {
    (gate.loading && gate.footer_visible)
        || gate.subagent_detail_visible
        || gate.plugin_search_cursor_visible
}

/// 100ms 动画时钟：仅当 spinner / 子代理详情 / 插件搜索光标真的在屏时写
/// `RENDER_HEARTBEAT`。空闲或动画滚出视口不写，避免无意义的整树重绘。
pub(crate) fn spawn_render_heartbeat(shutdown: CancellationToken) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut active_since: Option<Instant> = None;
        let mut last_frame = None;
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = peri_time::sleep(std::time::Duration::from_millis(100)) => {
                    let loading = atoms::ACP_STATE.state().read().is_loading;
                    let gate = AnimationGate {
                        loading,
                        footer_visible: crate::kit::message_area::footer_animation_visible(),
                        subagent_detail_visible: crate::kit::panels::subagent_detail::animation_visible(),
                        plugin_search_cursor_visible: crate::kit::panels::plugin::search_cursor_visible(),
                    };
                    if should_tick_animation(gate) {
                        let since = *active_since.get_or_insert_with(peri_time::monotonic_now);
                        let frame = peri_time::elapsed_since(since).as_millis() / 100;
                        if last_frame != Some(frame) {
                            last_frame = Some(frame);
                            crate::kit::render_counters::record_animation_heartbeat();
                            atoms::RENDER_HEARTBEAT.set(atoms::RENDER_HEARTBEAT.get().wrapping_add(1));
                        }
                    } else {
                        active_since = None;
                        last_frame = None;
                    }
                }
            }
        }
    })
}

/// setup pass 的退出决策（纯函数，覆盖 completed / setup_only 组合）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetupPassOutcome {
    /// 向导完成且不是 setup-only：继续装配 ACP 并进入正常 shell。
    Continue,
    /// setup-only 完成：退出 0，不 attach ACP。
    ExitAfterSetup,
    /// setup-only 未完成（取消/失败）：退出非零。
    SetupIncomplete,
    /// 普通首次启动取消：保持既有成功退出语义。
    Cancelled,
}

/// 是否需要一次 SetupWizard pass：未配置 provider 或显式 setup-only。
pub(crate) fn setup_pass_required(needs_setup: bool, setup_only: bool) -> bool {
    needs_setup || setup_only
}

pub(crate) fn setup_pass_outcome(setup_only: bool, completed: bool) -> SetupPassOutcome {
    match (setup_only, completed) {
        (false, true) => SetupPassOutcome::Continue,
        (true, true) => SetupPassOutcome::ExitAfterSetup,
        (false, false) => SetupPassOutcome::Cancelled,
        (true, false) => SetupPassOutcome::SetupIncomplete,
    }
}

/// 构造 setup pass 草稿。
///
/// `state_from_config` 自带 `from_command=true`：交给 `merge_setup` 在配置仍可
/// 解析时保留用户已有的档位选择。`offline_completion` 单独标记本 pass 发生在
/// ACP 装配之前，没有在线 `update_config`，完成时直接置 `SETUP_COMPLETED`。
pub(crate) fn setup_pass_draft(
    cfg: &crate::config::PeriConfig,
) -> crate::app::setup_wizard::SetupWizardState {
    let mut draft = crate::app::setup_wizard::state_from_config(cfg);
    draft.offline_completion = true;
    draft
}

/// 使用 ratatui-kit 的全屏模式启动 TUI。
///
/// 接收 CLI 选项 + panic 通知 rx，完成 App+ACP 构建后
/// spawn kit 四链路（notifier / bridge / submit_consumer / service_snapshot），
/// 进入 ratatui-kit 全屏。
///
/// 返回前调用一次 `teardown_app`：显式关闭 ACP transport 并等待 host 收口（任务/会话排空后关闭部署资源与 Langfuse）。
/// 关闭报告不完整时仍会退出并 Drop App，不安排重试，也不保证未完成资源已 join。
pub async fn run_kit_fullscreen(
    opts: TuiLaunchOptions,
    mut panic_notify_rx: mpsc::UnboundedReceiver<String>,
) -> Result<()> {
    // 1. 初始化全局 atoms（必须在 element! 之前）
    atoms::init_atoms();
    // Mermaid 流式预览的唯一排版线程；无 TUI 的测试/CLI 路径不启动。
    crate::kit::mermaid::init_preview_worker();

    // 1a. 终端能力探测（一次）：NO_COLOR / TERM=dumb / COLORTERM / TERM_PROGRAM。
    //     写入 TERMINAL_CAPS atom，渲染层据此做 NO_COLOR 剥离与符号降级（§4.1/§12）。
    atoms::TERMINAL_CAPS.set(crate::kit::terminal_caps::detect_caps());
    // 1a2. reduced motion（一次）：只关装饰性扫光，spinner 节拍照旧。
    atoms::REDUCED_MOTION.set(crate::kit::terminal_caps::detect_reduced_motion());

    // 1b. 从磁盘加载输入历史到 INPUT_HISTORY atom（文件不存在则静默跳过）
    input_history::load_history();

    // 2. 构建 App + ACP server/client
    // [Fix P0] panic_notify_rx 不再传给 build_app_and_acp（其仅丢弃）——
    // 改由下方 3a 的消费 task 持有，收到 panic 通知后在状态栏提示用户。
    let (mut app, mut acp_client) = crate::launch::build_app_and_acp(&opts, None).await?;

    // 2b. H2: 把 peri_config 共享句柄塞到全局 OnceLock，让 ModelPanel 等组件
    //     在 #[component] 闭包里能直接 write active_alias。ACP server 持同一 Arc。
    let _ = atoms::PERI_CONFIG_HANDLE.set(app.services.peri_config.clone());
    // 2b1. 配置源句柄：读写路径决策的唯一事实源（全局 + 工作区布局在
    //     App::try_new 时一次性确定）。TUI 面板保存经 save_effective 走此句柄，
    //     ACP host 的 persist_config 与它共享同一 Arc——两处写回不可能分叉。
    let _ = atoms::CONFIG_SOURCE_HANDLE.set(app.config_source.clone());
    // S7.5：TUI 本地投影默认开启（未配置 = 开启，显式 false = 关闭）；启动时只写一次。
    // 本开关与服务端 `peri.historyWindowV1` 协商结果相互独立，后者 fail-closed。
    let history_window_beta = app
        .config_source
        .snapshot()
        .map(|snapshot| {
            crate::kit::history_window::history_window_beta_enabled_from_flags(snapshot.flags())
        })
        .unwrap_or_else(|| {
            crate::kit::history_window::history_window_beta_enabled(
                &app.services.peri_config.read(),
            )
        });
    crate::kit::history_window::apply_history_window_beta(history_window_beta);
    // H5a：History V2 本地 beta 默认关闭；只有显式 `history-v2=true` 才尝试协商。
    // 是否真正启用仍由 initialize 的服务端回显决定（fail-closed）。
    let history_v2_beta = app
        .config_source
        .snapshot()
        .map(|snapshot| {
            crate::kit::history_v2::history_v2_beta_enabled_from_flags(snapshot.flags())
        })
        .unwrap_or_else(|| {
            crate::kit::history_v2::history_v2_beta_enabled(&app.services.peri_config.read())
        });
    crate::kit::history_v2::apply_history_v2_beta(history_v2_beta);
    // 2b0. 从 AppConfig.extra 提取旧 TUI 键初始化 TuiConfig（向后兼容）
    {
        let cfg = app.services.peri_config.read();
        let tui_config = app
            .config_source
            .snapshot()
            .map(|snapshot| snapshot.ui().clone())
            .unwrap_or_else(|| crate::config::TuiConfig::from_extra(&cfg.config.extra));
        let _ =
            atoms::TUI_CONFIG_HANDLE.set(std::sync::Arc::new(parking_lot::RwLock::new(tui_config)));
    }
    // 2b2. i18n: 根据配置语言初始化 thread_local LcRegistry。
    //     组件通过 crate::i18n::tr() / tr_args() 读取翻译文本。
    {
        let cfg = app.services.peri_config.read();
        crate::i18n::init(cfg.config.language.as_deref());
        // 加载配置中的主题（默认 peri-dark）
        let theme_name = atoms::TUI_CONFIG_HANDLE
            .get()
            .and_then(|h| h.read().theme.clone())
            .unwrap_or_else(|| "peri-dark".to_string());
        match peri_theme::loader::load_theme(&theme_name) {
            Ok(theme) => peri_theme::atoms::init_theme_atoms(theme),
            Err(e) => tracing::warn!(
                "failed to load theme '{}': {}, using default",
                theme_name,
                e
            ),
        }
        // 每日色彩：启动时自动检查日期，若需更换则在同 mode 内 deterministic 选取
        let daily_enabled = atoms::TUI_CONFIG_HANDLE
            .get()
            .map(|h| h.read().daily_color)
            .unwrap_or(false);
        if daily_enabled {
            let today = peri_time::calendar_date(
                peri_time::now_wall(),
                peri_time::CalendarConvention::HostLocal,
            )
            .to_string();
            let needs_switch = atoms::TUI_CONFIG_HANDLE
                .get()
                .map(|h| {
                    let tui = h.read();
                    tui.daily_color_date.as_deref().is_none_or(|d| d != today)
                })
                .unwrap_or(true);
            if needs_switch {
                let current_mode = peri_theme::atoms::THEME_ATOM.state().read().mode;
                // 收集同 mode 的所有可用主题
                let same_mode_themes: Vec<String> = peri_theme::loader::list_available_themes()
                    .into_iter()
                    .filter(|name| {
                        peri_theme::loader::load_theme(name)
                            .map(|t| t.mode == current_mode)
                            .unwrap_or(false)
                    })
                    .collect();
                if !same_mode_themes.is_empty() {
                    let mut hasher = std::hash::DefaultHasher::new();
                    format!("{}-{:?}", today, current_mode).hash(&mut hasher);
                    let hash_val = hasher.finish();
                    let idx = (hash_val as usize) % same_mode_themes.len();
                    let selected = &same_mode_themes[idx];
                    if selected != &theme_name {
                        tracing::info!(
                            "daily color: switching from '{}' to '{}' for {}",
                            theme_name,
                            selected,
                            today
                        );
                        match peri_theme::loader::load_theme(selected) {
                            Ok(theme) => peri_theme::atoms::init_theme_atoms(theme),
                            Err(e) => {
                                tracing::warn!("daily color: failed to load '{}': {}", selected, e)
                            }
                        }
                    }
                }
                // 更新日期到 TUI_CONFIG_HANDLE
                if let Some(handle) = atoms::TUI_CONFIG_HANDLE.get() {
                    let mut tui = handle.write();
                    tui.daily_color_date = Some(today);
                    drop(tui);
                }
                // 同步到 PeriConfig.extra 并保存
                if let Some(peri_handle) = atoms::PERI_CONFIG_HANDLE.get() {
                    let tui = atoms::TUI_CONFIG_HANDLE
                        .get()
                        .expect(
                            "TUI configuration handle is installed before its update listener runs",
                        )
                        .read();
                    let mut peri = peri_handle.write();
                    tui.sync_to_extra(&mut peri.config.extra);
                    drop(tui);
                    drop(peri);
                    // re-read for save
                    let peri = peri_handle.read();
                    crate::config::save_effective(&peri)
                        .unwrap_or_else(|e| tracing::warn!("Failed to save daily color date: {e}"));
                }
            }
        }
    }
    // 2c. H1a: 把 SharedPermissionMode 句柄塞到全局 OnceLock，让 ConfigPanel
    //     提供无会话时的默认权限显示；当前会话权限经 ACP 读取和修改。
    let _ = atoms::PERMISSION_MODE_HANDLE.set(app.services.permission_mode.clone());

    // 2e. 首次启动未配置 Provider，或显式 --setup / PERI_ACP_SETUP：
    //     SetupWizard 独占一个 fullscreen 生命周期。wizard 即使是引导界面也
    //     支持 Esc/q 退出（避免首次启动锁死）。
    //
    //     预填现有配置供编辑；`from_command` 保持 `state_from_config` 的 true，
    //     使配置仍可解析时 `merge_setup` 不覆盖用户的档位选择。本 pass 发生在
    //     ACP 装配之前，没有可调用的在线 update_config，因此用
    //     `offline_completion` 标记：完成时直接置 SETUP_COMPLETED，entry 据此
    //     决定 attach 或退出。SETUP_COMPLETED 显式清零，防止复用同一进程的旧
    //     完成状态让取消被误判为完成。
    let needs_setup = {
        let cfg = app.services.peri_config.read();
        crate::app::setup_wizard::needs_setup(&cfg.config)
    };
    if setup_pass_required(needs_setup, opts.setup_only) {
        if let Some(handle) = atoms::PERI_CONFIG_HANDLE.get() {
            *atoms::SETUP_WIZARD.state().write() = setup_pass_draft(&handle.read());
        }
        *atoms::SETUP_COMPLETED.state().write() = false;
        *atoms::WIZARD_ACTIVE.state().write() = true;
        *atoms::SETUP_PREFLIGHT.state().write() = true;
        tracing::info!(
            needs_setup,
            setup_only = opts.setup_only,
            "kit entry: 触发 SetupWizard"
        );
    }

    let shutdown = CancellationToken::new();

    // 3. Panic 通知消费——任意线程 panic（agent task / 渲染线程）时在状态栏
    //     显示提示，不再静默（原实现把 rx 传入 build_app_and_acp 后丢弃）。
    //     panic hook 见 kit/panic.rs：记录日志 + PANIC_NOTIFY 通道。
    {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    msg = panic_notify_rx.recv() => {
                        let Some(msg) = msg else { break };
                        tracing::error!("PANIC_NOTIFY consumed: {}", msg);
                        // 消息含完整 backtrace 可能数 KB，状态栏只取首行摘要
                        let first_line = msg.lines().next().unwrap_or(&msg).to_string();
                        let summary = if first_line.chars().count() > 120 {
                            let truncated: String = first_line.chars().take(120).collect();
                            format!("{}…", truncated)
                        } else {
                            first_line
                        };
                        *atoms::NOTIFICATION.state().write() = Some(atoms::Notification {
                            message: format!("⚠️ 内部错误：{}（详见日志）", summary),
                            until: peri_time::monotonic_now() + std::time::Duration::from_secs(30),
                        });
                        atoms::RENDER_HEARTBEAT.set(atoms::RENDER_HEARTBEAT.get().wrapping_add(1));
                    }
                }
            }
        });
    }

    // 3b. 渲染看门狗——只在极低频写一次 RENDER_HEARTBEAT，兜底「EventStream 在
    //     终端切走后永久阻塞」的终端。正常空闲不写：FocusGained/Resize 是非鼠标
    //     事件，ratatui-kit 渲染循环对它们无条件重绘，切回终端/改尺寸无需心跳。
    {
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = peri_time::sleep(std::time::Duration::from_secs(30)) => {
                        crate::kit::render_counters::record_watchdog_heartbeat();
                        atoms::RENDER_HEARTBEAT.set(
                            atoms::RENDER_HEARTBEAT.get().wrapping_add(1)
                        );
                    }
                }
            }
        });
    }

    let _render_counter_reporter = crate::kit::render_counters::spawn_reporter(shutdown.clone());

    let _heartbeat = spawn_render_heartbeat(shutdown.clone());

    // 首次启动先让向导独占一个 fullscreen 生命周期。成功保存后
    // AppShell 才退出该 pass，随后在同一 App/共享配置上装配 ACP；取消或
    // 关闭向导直接沿 teardown 退出，不能落入无消费者的离线主界面。
    if *atoms::SETUP_PREFLIGHT.state().read() {
        let _ = execute!(
            std::io::stdout(),
            EnableMouseCapture,
            EnableBracketedPaste,
            EnableFocusChange
        );
        let setup_result = element!(AppShell).fullscreen().await;
        let _ = execute!(
            std::io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste
        );
        if let Err(error) = setup_result {
            shutdown.cancel();
            crate::kit::program_status::clear();
            crate::launch::teardown_app(&mut app).await;
            return Err(error.into());
        }
        // setup-only 完成即退出，不 attach ACP；未完成（取消/失败）必须让进程
        // 以非零退出，不能被普通首次启动的取消语义吞掉。普通 peri 的取消
        // 行为保持不变。
        match setup_pass_outcome(opts.setup_only, *atoms::SETUP_COMPLETED.state().read()) {
            SetupPassOutcome::Continue => {
                *atoms::SETUP_PREFLIGHT.state().write() = false;
                acp_client = match crate::launch::attach_acp(&mut app).await {
                    Ok(client) => Some(client),
                    Err(error) => {
                        shutdown.cancel();
                        crate::kit::program_status::clear();
                        crate::launch::teardown_app(&mut app).await;
                        return Err(error);
                    }
                };
            }
            SetupPassOutcome::ExitAfterSetup => {
                shutdown.cancel();
                crate::kit::program_status::clear();
                crate::launch::teardown_app(&mut app).await;
                return Ok(());
            }
            SetupPassOutcome::SetupIncomplete => {
                shutdown.cancel();
                crate::kit::program_status::clear();
                crate::launch::teardown_app(&mut app).await;
                return Err(anyhow::anyhow!("Setup cancelled or incomplete"));
            }
            SetupPassOutcome::Cancelled => {
                shutdown.cancel();
                crate::kit::program_status::clear();
                crate::launch::teardown_app(&mut app).await;
                return Ok(());
            }
        }
    }

    // Start snapshots only after setup has either completed and attached ACP,
    // or was skipped for an already configured process. A client-less snapshot
    // would permanently retain offline session/model state.
    let snapshot_src =
        build_snapshot_source(&app, acp_client.as_ref().map(|(client, _)| client.clone()));
    let _snapshot_handle =
        crate::kit::service_snapshot::spawn_service_snapshot(snapshot_src, shutdown.clone());

    // A first fullscreen pass owns these transient controls. Clear exit and
    // quit state before mounting the normal shell so a setup cancellation or
    // completion cannot immediately terminate the second pass.
    *atoms::EXIT_REQUESTED.state().write() = false;
    *atoms::QUIT_PENDING_SINCE.state().write() = None;
    *atoms::LAST_CTRL_C_PROCESSED.state().write() = None;

    // 4. 配置就绪后接通 kit 四链路，随后才进入正常交互界面。
    if let Some((client, notification_rx)) = acp_client {
        // 4a. SUBMIT channel：InputArea → submit_consumer
        let (submit_tx, submit_rx) = mpsc::unbounded_channel::<SubmitRequest>();
        let _ = atoms::SUBMIT_TX.set(submit_tx);
        let (steer_tx, steer_rx) = mpsc::unbounded_channel();
        let _ = crate::kit::steer_state::STEER_TX.set(steer_tx);

        // 4b. REWIND_ACTION channel：RewindPopup → rewind_consumer
        let (rewind_tx, rewind_rx) = mpsc::unbounded_channel();
        let _ = atoms::REWIND_ACTION_TX.set(rewind_tx);

        // 4b1. ASK_USER_RESPONSE channel：AskUserPanel / 拒绝确认 → ask_user_consumer
        let (ask_user_tx, ask_user_rx) = mpsc::unbounded_channel::<AskUserResponseAction>();
        let _ = atoms::ASK_USER_RESPONSE_TX.set(ask_user_tx);

        // 4b3. HITL_RESPONSE channel：HitlPopup → hitl_response_consumer
        let (hitl_tx, hitl_rx) = mpsc::unbounded_channel::<HitlResponseAction>();
        let _ = atoms::HITL_RESPONSE_TX.set(hitl_tx);

        // 4b2. THREAD_LOAD channel：ThreadBrowser → thread_load_consumer（H3）
        let (thread_load_tx, thread_load_rx) = mpsc::unbounded_channel();
        let _ =
            atoms::THREAD_LOAD_TX.set(ThreadLoadDispatcher::new(thread_load_tx, client.clone()));

        // 4b2a. HISTORY_PAGES channel：message_area 滚动触发 → history_page_consumer。
        // 与 THREAD_LOAD 分开：历史页只读浏览，不参与会话装配、生命周期锁与 load
        // reservation（未取 reservation 的请求不阻塞提交，也不改会话绑定）。
        let (history_pages_tx, history_pages_rx) = mpsc::unbounded_channel();
        let _ = atoms::HISTORY_PAGES_TX.set(history_pages_tx);
        let _history_page_consumer = crate::kit::history_page_consumer::spawn_history_page_consumer(
            client.clone(),
            history_pages_rx,
            shutdown.clone(),
        );

        // 4b2b. HISTORY_WINDOW channel：S5.4 窗口 open/page/seek（默认开关关闭）。
        let (history_window_tx, history_window_rx) = mpsc::unbounded_channel();
        let _ = atoms::HISTORY_WINDOW_TX.set(history_window_tx);
        let _history_window_consumer =
            crate::kit::history_page_consumer::spawn_history_window_consumer(
                client.clone(),
                history_window_rx,
                shutdown.clone(),
            );

        // 4b2c. HISTORY_V2 channel：H5c 的 open/page/seek/详情正文（V2 激活时唯一入口）。
        // 与 V1 窗口队列互斥：`window_path_enabled()` 在 V2 激活时返回 false。
        let (history_v2_tx, history_v2_rx) = mpsc::unbounded_channel();
        *atoms::HISTORY_V2_TX
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(history_v2_tx);
        let _history_v2_consumer = crate::kit::history_v2::consumer::spawn_history_v2_consumer(
            client.clone(),
            history_v2_rx,
            shutdown.clone(),
        );

        // 4a2. CANCEL channel：event_handlers Ctrl+C → cancel_consumer
        let (cancel_tx, cancel_rx) = mpsc::unbounded_channel::<()>();
        let _ = atoms::CANCEL_TX.set(cancel_tx);

        // 4c. bridge channel：唯一 forwarder → acp_bridge
        let (bridge_tx, bridge_rx) = mpsc::channel(crate::kit::acp_bridge::BRIDGE_QUEUE_CAPACITY);
        // LOCAL_EVENT_TX：本地提交、V2 视图/恢复重放与 notifier 实时通知的唯一有序
        // 入口。notifier 也写入这条 FIFO，恢复重放未转发完时实时通知不会越序到达
        // bridge；有界背压只作用在 forwarder 与 bridge 之间。
        let (local_event_tx, mut local_event_rx) = mpsc::unbounded_channel::<AcpEventWithEpoch>();
        atoms::install_local_event_tx(local_event_tx.clone());
        // Mini bridge task：把本地 FIFO 串行送入 bridge。local event 由用户输入节奏
        // 驱动，入口保持无界；写入 bridge 的边界仍受 BRIDGE_QUEUE_CAPACITY 约束。
        tokio::spawn(async move {
            while let Some(ev) = local_event_rx.recv().await {
                if bridge_tx.send(ev).await.is_err() {
                    break;
                }
            }
        });

        // 4d. 启动三链路（render_bridge 已删除）
        let _notifier_handle = crate::kit::acp_notifier::spawn_kit_notifier_with_client(
            notification_rx,
            BridgeSink::ordered(local_event_tx),
            shutdown.clone(),
            client.clone(),
        );
        let _bridge_handle =
            crate::kit::acp_bridge::spawn_acp_bridge(bridge_rx, shutdown.clone(), client.clone());
        let cwd = app.services.cwd.clone();
        let cwd_for_init = cwd.clone();
        // Establish resume/continue ownership before any spawned submit task can
        // choose session/new. The reservation and later ensure/load decision are
        // serialized by the client's lifecycle operation gate.
        if opts.resume_session.is_some() || opts.continue_session {
            client.reserve_startup_restore().await;
        }
        // 4dz. ACP client handle — for panels to send raw requests
        let _ = atoms::ACP_CLIENT_HANDLE.set(std::sync::Arc::new(client.clone()));
        let specs: Vec<peri_acp_types::command::command_route::UiCommandSpec> =
            crate::kit::ui_command::ui_command_specs()
                .iter()
                .map(
                    |spec| peri_acp_types::command::command_route::UiCommandSpec {
                        name: spec.name.into(),
                        aliases: spec.aliases.iter().map(|alias| (*alias).into()).collect(),
                        description: spec.description.into(),
                        args: None,
                    },
                )
                .collect();
        if let Err(error) = client.register_ui_commands(&specs).await {
            if crate::kit::atoms::HISTORY_V2.get() {
                // beta 开启时 initialize 失败不能继续：后续 session/new|load 会落到标准
                // 全量回放，UI 看起来正常但协议已与用户选择不符。启动期显式失败。
                shutdown.cancel();
                client.close();
                teardown_app(&mut app).await;
                return Err(anyhow::anyhow!(
                    "History V2 initialize failed: {error}. 服务端未启用/不支持 History V2；关闭 beta 后重试"
                ));
            }
            tracing::warn!(error = %error, "kit: ui command capability negotiation failed");
        } else if let Err(message) = client.require_history_v2_startup() {
            shutdown.cancel();
            client.close();
            teardown_app(&mut app).await;
            return Err(anyhow::anyhow!(message));
        }
        let _steer_handle = crate::kit::steer_consumer::spawn_steer_consumer(
            client.clone(),
            steer_rx,
            cwd.clone(),
            shutdown.clone(),
        );
        let _submit_handle = crate::kit::submit_consumer::spawn_submit_consumer(
            client.clone(),
            submit_rx,
            cwd.clone(),
            shutdown.clone(),
        );
        let _rewind_handle = crate::kit::rewind_action::spawn_rewind_consumer(
            client.clone(),
            rewind_rx,
            shutdown.clone(),
        );
        let _ask_user_handle = crate::kit::ask_user_action::spawn_ask_user_consumer(
            client.clone(),
            ask_user_rx,
            shutdown.clone(),
        );
        let _hitl_handle = crate::kit::hitl_response::spawn_hitl_response_consumer(
            client.clone(),
            hitl_rx,
            shutdown.clone(),
        );
        let _thread_load_handle = crate::kit::thread_load_consumer::spawn_thread_load_consumer(
            client.clone(),
            thread_load_rx,
            cwd,
            shutdown.clone(),
        );
        let _cancel_handle = crate::kit::submit_consumer::spawn_cancel_consumer(
            client.clone(),
            cancel_rx,
            shutdown.clone(),
        );

        // 4e. workflow snapshot poll — periodic pull of workflow run state
        let _workflow_poll_handle = crate::kit::workflow_snapshot::spawn_workflow_poll(
            Arc::new(client.clone()),
            shutdown.clone(),
        );

        // 4e. 初始化会话——在 notifier/bridge 就绪后立即创建 session，
        //     触发服务器发送 AvailableCommandsUpdate（含 skills），确保
        //     slash 补全弹窗在首次输入前就有数据。
        //     **[TRAP]** 必须将返回的 session_id 写入 ACTIVE_SESSION_ID
        //     + 递增 BRIDGE_RESET_COUNTER。不写 ACTIVE_SESSION_ID 则
        //     acp_bridge 的 state.active_session_id 保持空值，后续全部
        //     携带真实 session_id 的 ACP 事件均被 session filter 丢弃
        //     → 渲染管线断流，消息区显示为空。
        if opts.resume_session.is_none() && !opts.continue_session {
            let client = client.clone();
            tokio::spawn(async move {
                // 5a. 上送 ui 域命令明细（设计 §88，Phase 3 caps 通道）：必须在
                //     new_session 之前完成 caps 协商（initialize 为进程级一次性），
                //     host 将明细注册为 ui:* 条目 → 投影回推刷新补全缓存。
                //     上送失败仅 warn——host 回退 all_enabled 兜底明细（11 条
                //     旧表），不阻断会话创建（R2 双写窗口防御）。
                match client.ensure_session(&cwd_for_init, None).await {
                    Ok(session_id) => {
                        tracing::info!(%session_id, "kit: initial session created");
                        debug_assert_eq!(
                            atoms::ACTIVE_SESSION_ID.state().read().as_str(),
                            session_id
                        );
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "kit: initial session creation failed");
                        // 启动时这次创建此前只有日志：界面既没有会话也没有原因，用户
                        // 看到的只是「发不出消息」。会话存储未登记这类可修复的原因必须
                        // 让用户看见（登记确认也可能因为窗口装不下而没能呈现）。
                        *atoms::NOTIFICATION.state().write() = Some(atoms::Notification {
                            message: crate::i18n::tr_args(
                                "session-creation-failed",
                                &[("error".into(), e.to_string().into())],
                            ),
                            until: peri_time::monotonic_now() + std::time::Duration::from_secs(15),
                        });
                    }
                }
            });
        }

        // 4f. I17-A：CLI -c/-r 会话恢复——在 acp_client + THREAD_LOAD_TX 就绪后
        //     启动前已在 client operation gate 建立 restore reservation；异步
        //     查找目标期间首次 submit 的 ensure 会等待，选定目标后直接走同一
        //     client gate 的 startup load，不与普通 `/thread` channel 竞争。
        if opts.resume_session.is_some() || opts.continue_session {
            // 第一帧就按「恢复中」呈现聊天界面；首个非空快照到达后由消息区清除。
            atoms::SESSION_RESTORING.set(true);
            let restore_client = client.clone();
            let cwd_for_restore = app.services.cwd.clone();
            let resume_id = opts.resume_session.clone();
            tokio::spawn(async move {
                let thread_id = match resume_id.as_deref() {
                    Some(id) => Ok(Some(id.to_string())),
                    None => {
                        restore_client
                            .latest_thread_in_directory(&cwd_for_restore)
                            .await
                    }
                };
                match thread_id {
                    Ok(Some(id)) => {
                        match restore_client
                            .load_startup_session(&id, &cwd_for_restore, None)
                            .await
                        {
                            Ok(_) => {
                                // 会话可能确实为空：留出充足的投影窗口（慢盘的大页也
                                // 可能晚于 RPC 响应落地），仍未出现内容才回到欢迎页。
                                tokio::spawn(async {
                                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                                    if atoms::VIEW_MODELS.state().read().items.is_empty() {
                                        atoms::SESSION_RESTORING.set(false);
                                    }
                                });
                            }
                            Err(e) => {
                                atoms::SESSION_RESTORING.set(false);
                                tracing::warn!(error = %e, "kit 恢复：startup load_session 失败");
                                crate::kit::thread_load_consumer::notify_restore_error(
                                    &e.to_string(),
                                );
                            }
                        }
                    }
                    Ok(None) => {
                        atoms::SESSION_RESTORING.set(false);
                        restore_client.release_startup_restore().await;
                        tracing::warn!("kit 恢复：没有可恢复 thread，允许首次提交创建会话");
                    }
                    Err(error) => {
                        atoms::SESSION_RESTORING.set(false);
                        restore_client.fail_startup_restore(&error).await;
                        crate::kit::thread_load_consumer::notify_restore_error(&error.to_string());
                    }
                }
            });
        }
    } else {
        tracing::warn!("kit 路径：无 ACP provider，TUI 仅以离线模式运行（无 agent 交互）");
    }

    // 5. 进入 ratatui-kit 全屏 event loop（fullscreen 自管 raw mode + alt screen）。
    // ratatui::init() 默认不启用鼠标捕获；未启用时很多终端会把滚轮转成 Up/Down。
    // 必须显式启用，才能让消息区收到 MouseEventKind::Scroll*，避免和键盘方向键语义混淆。
    let _ = execute!(
        std::io::stdout(),
        EnableMouseCapture,
        EnableBracketedPaste,
        EnableFocusChange
    );

    // 5a. 防御性 SIGINT 拦截——macOS 上部分终端在 raw mode 下仍可能对 Ctrl+C 发送
    // SIGINT（或 ratatui-kit 的 raw mode 未完全生效）。此 handler 吞掉 SIGINT 避免
    // 进程被 kernel 强制终止；Ctrl+C 的事件级处理由 Global handler（event_handlers.rs）
    // 独立完成，两者互不干扰。
    let sigint_shutdown = shutdown.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = sigint_shutdown.cancelled() => break,
                _ = tokio::signal::ctrl_c() => {
                    tracing::warn!(
                        "SIGINT received at process level — swallowed (handled by TUI event handler)"
                    );
                }
            }
        }
    });

    // 5a2. SIGTERM 走正常退出：外部停止（PTY/服务管理）若直接终止进程，host 来不及
    // 排空 turn 的 durable 工作意图，下一次进入会把刚完成的会话误判为中断恢复。
    // 复用 /exit 的退出通道，让 fullscreen 返回后执行既有的 shutdown + teardown。
    #[cfg(unix)]
    {
        let sigterm_shutdown = shutdown.clone();
        tokio::spawn(async move {
            let Ok(mut sigterm) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            else {
                return;
            };
            tokio::select! {
                _ = sigterm_shutdown.cancelled() => {}
                _ = sigterm.recv() => {
                    tracing::info!("SIGTERM received; requesting graceful TUI shutdown");
                    // OSC 7577：终端正要消失，恢复命令必须保留，fullscreen 返回后的
                    // clear 会读到这个标记并跳过。
                    crate::kit::program_resume::mark_signal_exit();
                    atoms::EXIT_REQUESTED.set(true);
                    atoms::RENDER_HEARTBEAT.set(atoms::RENDER_HEARTBEAT.get().wrapping_add(1));
                }
            }
        });
    }

    let result = element!(AppShell).fullscreen().await;
    let _ = execute!(
        std::io::stdout(),
        DisableMouseCapture,
        DisableBracketedPaste
    );

    // 正常退出：清除 OSC 7501 根记录——done/error 会跨进程存活，不清会留在外层。
    crate::kit::program_status::clear();
    // 正常退出同样清除 OSC 7577 恢复命令；SIGTERM 触发的退出跳过（终端正要消失，
    // 恢复命令必须保留），SIGHUP 未处理，进程直接退出，天然不清理。
    crate::kit::program_resume::clear();

    // 5b. 退出提示——fullscreen 返回时 ratatui-kit 已 restore 终端（RestoreGuard），
    //     此处 stdout 只归本线程写；无会话（setup 取消、离线模式）不打印。
    crate::kit::exit_hint::print_resume_hint();

    // 6. 退出前触发 shutdown，让后台任务干净退出
    shutdown.cancel();

    // 7. 单次 teardown；随后 App Drop，不建立后台重试或完整 drain 保证。
    crate::launch::teardown_app(&mut app).await;

    result?;
    Ok(())
}

/// 从 `App.services` 提取 Arc 共享字段构造 `SnapshotSource`。
///
/// 关键技巧：`ResourceMonitor` 独立新建（采样进程级数据，多实例不影响正确性），
/// 避免 `ServiceRegistry.resource_monitor: Mutex<ProcessResourceMonitor>`（非 Arc）
/// 的所有权冲突。
fn build_snapshot_source(
    app: &crate::app::App,
    client: Option<crate::acp_client::AcpTuiClient>,
) -> SnapshotSource {
    use crate::kit::atoms::{HookSummary, PluginSummary, ProviderSummary};

    let s = &app.services;

    // H1b/c: 从 plugin_data 一次性派生 hooks/plugins 静态列表
    let (hooks, plugins) = match &s.plugin_data {
        Some(pd) => {
            let hooks: Vec<HookSummary> = pd
                .all_hooks
                .iter()
                .map(|h| HookSummary {
                    event: format!("{:?}", h.event).to_lowercase(),
                    plugin_name: h.plugin_name.clone(),
                    command: format!("{:?}", h.hook).chars().take(120).collect(),
                    matcher: h.matcher.clone(),
                })
                .collect();
            let plugins: Vec<PluginSummary> = pd
                .plugins
                .iter()
                .map(|p| PluginSummary {
                    name: p.name.clone(),
                    version: p.version.clone(),
                    enabled: true, // 已加载的插件即视为 enabled
                    root: p.install_path.display().to_string(),
                    description: p.manifest.description.clone(),
                    marketplace: p.marketplace.clone(),
                    author: p.manifest.author.as_ref().map(|a| a.name.clone()),
                    skills_count: p.skills_roots.len(),
                    commands_count: p.commands.len(),
                    agents_count: p.agents_dirs.len(),
                    mcp_count: p.mcp_servers.len(),
                    install_scope: None,
                    toggle_supported: Some(false),
                    management_error: Some("startup plugin projection is read-only".into()),
                    load_error: None,
                })
                .collect();
            (hooks, plugins)
        }
        None => (Vec::new(), Vec::new()),
    };

    // H1f: 从 peri_config 派生 providers
    let providers: Vec<ProviderSummary> = {
        let cfg = s.peri_config.read();
        let active_profile_provider = cfg
            .config
            .profiles
            .get(&cfg.config.active_alias)
            .map(|p| p.provider.clone())
            .unwrap_or_default();
        cfg.config
            .providers
            .iter()
            .map(|p| {
                let has_api_key = !p.api_key.is_empty();
                let base_url = if p.base_url.is_empty() {
                    None
                } else {
                    Some(p.base_url.clone())
                };
                ProviderSummary {
                    id: p.id.clone(),
                    provider_type: p.provider_type.clone(),
                    is_active: p.id == active_profile_provider,
                    has_api_key,
                    has_chatgpt_plan: matches!(
                        &p.auth,
                        Some(peri_acp::provider::config::ProviderAuthConfig::ChatGptPlan { .. })
                    ),
                    base_url,
                }
            })
            .collect()
    };

    SnapshotSource {
        cwd: s.cwd.clone(),
        client,
        peri_config: s.peri_config.clone(),
        permission_mode: s.permission_mode.clone(),
        resource_monitor: Arc::new(Mutex::new(ProcessResourceMonitor::new())),
        hooks,
        plugins,
        providers,
    }
}

#[cfg(test)]
#[path = "entry_setup_test.rs"]
mod setup_tests;

#[cfg(test)]
#[path = "entry_animation_gate_test.rs"]
mod animation_gate_tests;
