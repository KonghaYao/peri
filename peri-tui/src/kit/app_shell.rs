//! ratatui-kit AppShell root component.

use std::sync::Arc;

use parking_lot::Mutex;

use crate::kit::atoms;
use crate::kit::bg_task_area::BgTaskArea;
use crate::kit::event_handlers;
use crate::kit::image_overlay::ImageOverlay;
use crate::kit::layout::{CenterBand, SessionColumn};
use crate::kit::message_area::grid::GridSpec;
use crate::kit::panel_overlay::PanelOverlay;
use crate::kit::popup_overlay::PopupOverlay;
use crate::kit::setup_wizard::SetupWizard;
use crate::kit::status_bar::StatusBar;
use peri_theme::atoms::PALETTE_ATOM;
use ratatui_kit::prelude::*;
use ratatui_kit::ratatui::layout::Constraint;
use ratatui_kit::ratatui::layout::Direction;
use tracing::info;

#[component]
pub fn AppShell(mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    // 订阅全局状态
    let acp_state = hooks.use_atom(&atoms::ACP_STATE);
    let popup_kind = hooks.use_atom(&atoms::POPUP_KIND);
    let wizard_active = hooks.use_atom(&atoms::WIZARD_ACTIVE);
    let setup_preflight = hooks.use_atom(&atoms::SETUP_PREFLIGHT);
    let setup_chatgpt = hooks.use_atom(&atoms::SETUP_CHATGPT_PHASE);
    let active_panel = hooks.use_atom(&atoms::ACTIVE_PANEL);
    // 订阅渲染心跳：即使终端无输入，heartbeat 也能周期性唤醒 render loop，
    // 防止窗口切换后 EventStream 永久阻塞。
    let _heartbeat = hooks.use_atom(&atoms::RENDER_HEARTBEAT);
    // 触发 read 确保组件被注册为订阅者；read 返回的 u64 值没在其他地方用，
    // 仅用于保证 ratatui-kit 在 wait() 时将本组件 waker 注入 heartbeat 的订阅表。
    let _heartbeat_val = *_heartbeat.read();

    // [§12 / Q5] NO_COLOR 根级单点：整帧绘制完成后一次性剥离颜色，覆盖所有
    // surface（消息区、SubAgent 面板、弹窗）。能力位在这里订阅，hook 内部
    // 每帧读取 atom，避免跨帧持有 update 期的过期值。
    let _caps = hooks.use_atom(&atoms::TERMINAL_CAPS);
    // 图片查看器（P1 spec `2026-12-02-p1-tui-image-viewer` §2）：状态与绘制 hook
    // 注册在 NO_COLOR 剥离之前（post 顺序 = 注册序，剥离覆盖查看器）；事件/effect
    // 在全局快捷键之后挂载，Ctrl+C 仍先由全局处理器消费。
    let viewer_host = crate::kit::image_viewer_host::use_host(&mut hooks);
    hooks.use_hook(|| crate::kit::image_viewer_host::ViewerDrawHook::new(viewer_host));
    let _no_color = hooks.use_hook(crate::kit::no_color::NoColorFrameHook::new);

    // 禁用 ratatui-kit 的 Ctrl+C 自动退出——peri 自行管理三级优先级链
    // （Cancel→FirstQuit→Quit）。SystemContext 控制 fullscreen event loop 的
    // Ctrl+C 行为，设为 false 后 Ctrl+C 键盘事件会经 dispatch 流入 Global handler，
    // 由 event_handlers.rs 处理双击退出和 agent 取消。
    {
        let mut ctx = hooks.use_context_mut::<SystemContext>();
        ctx.set_auto_quit_on_ctrl_c(false);
    }

    // exit_fn 是 ratatui-kit 的退出闭包，调用后 fullscreen event loop 结束，
    // 随后 entry.rs 执行终端恢复 + shutdown + teardown_app。
    // 将它包在 Arc<Mutex<Option<...>>> 中共享给两个消费端：
    //   1. Ctrl+C 全局处理器（event_handlers）
    //   2. /exit 命令 effect（use_effect 订阅 EXIT_REQUESTED 原子）
    let exit_fn = hooks.use_exit();
    let exit_shared = Arc::new(Mutex::new(Some(exit_fn)));

    // 注册 Ctrl+C 全局事件处理器
    let exit_for_ctrl_c = exit_shared.clone();
    event_handlers::register_global_handlers(
        &mut hooks,
        Handler::from(move |_: ()| {
            if let Some(mut f) = exit_for_ctrl_c.lock().take() {
                f();
            }
        }),
    );
    event_handlers::register_root_handlers(&mut hooks);

    // 图片查看器的订阅/effect/鼠标键盘路由：父组件先于子树注册，打开期间
    // 持有全屏鼠标与键盘输入；绘制已在上方注册（NO_COLOR 之前）。
    crate::kit::image_viewer_host::mount(&mut hooks, viewer_host);

    // /exit 命令——订阅 EXIT_REQUESTED 原子，submit_consumer 设为 true 时触发。
    let exit_requested_handle = hooks.use_atom(&atoms::EXIT_REQUESTED);
    let exit_requested_val = *exit_requested_handle.read();
    let exit_for_cmd = exit_shared.clone();
    hooks.use_effect(
        move || {
            if exit_requested_val {
                info!("app_shell: /exit received, calling exit_fn");
                if let Some(mut f) = exit_for_cmd.lock().take() {
                    f();
                }
            }
        },
        (exit_requested_val,),
    );

    // OSC 7501：把程序状态交给外层终端/agent inbox（如 herdr）。写在 effect 里
    // 是因为 effect 与绘制同线程串行，不会把状态序列插进一帧中间。
    let program_status_handle = hooks.use_atom(&atoms::PROGRAM_STATUS);
    let program_status_val = *program_status_handle.read();
    hooks.use_effect(
        move || crate::kit::program_status::report(program_status_val),
        (program_status_val,),
    );

    // OSC 7577：把「终端重启后如何恢复本会话」交给终端。同样写在 effect 里，
    // 与绘制同线程串行。会话变化时重报（切换/新建会话），变为空时清除。
    let active_session_handle = hooks.use_atom(&atoms::ACTIVE_SESSION_ID);
    let active_session_val = active_session_handle.read().clone();
    let active_session_dep = active_session_val.clone();
    hooks.use_effect(
        move || {
            if active_session_val.is_empty() {
                crate::kit::program_resume::clear();
            } else {
                crate::kit::program_resume::report(&active_session_val);
            }
        },
        (active_session_dep,),
    );

    let setup_preflight_active = *setup_preflight.read();
    let wizard_open = *wizard_active.read();
    let setup_phase = *setup_chatgpt.read();
    let active_panel_kind = *active_panel.read();
    hooks.use_effect(
        move || {
            if !setup_preflight_active || wizard_open || active_panel_kind.is_some() {
                return;
            }
            match setup_phase {
                Some(atoms::SetupChatGptPhase::Login) => {
                    atoms::SETUP_WIZARD.state().write().step =
                        crate::app::setup_wizard::SetupStep::Choose;
                    atoms::SETUP_CHATGPT_PHASE.set(None);
                    atoms::WIZARD_ACTIVE.set(true);
                }
                Some(atoms::SetupChatGptPhase::Model) => {
                    let ready = atoms::PERI_CONFIG_HANDLE.get().is_some_and(|config| {
                        !crate::app::setup_wizard::needs_setup(&config.read().config)
                    });
                    if ready {
                        atoms::SETUP_COMPLETED.set(true);
                        atoms::SETUP_CHATGPT_PHASE.set(None);
                    } else {
                        crate::chatgpt_auth::notify_key("setup-chatgpt-complete-model", 4);
                        crate::kit::panel_registry::open_panel(
                            crate::app::panel_types::PanelKind::Model,
                        );
                    }
                }
                None => {}
            }
        },
        (
            setup_preflight_active,
            wizard_open,
            setup_phase,
            active_panel_kind,
        ),
    );
    let exit_for_setup = exit_shared.clone();
    hooks.use_effect(
        move || {
            if setup_preflight_active
                && !wizard_open
                && setup_phase.is_none()
                && let Some(mut f) = exit_for_setup.lock().take()
            {
                f();
            }
        },
        (setup_preflight_active, wizard_open, setup_phase),
    );

    // [Fix P0] mount 时重装 panic hook，覆盖 ratatui::init() 的包装 hook。
    // ratatui 包装的 hook 会先 restore() 终端（向 stdout 写 escape 序列），
    // agent task 等非渲染线程 panic 时会导致界面乱码崩溃；重装后 panic
    // 只记录日志 + 通过 PANIC_NOTIFY 通知（entry.rs 消费显示）。
    hooks.use_effect(
        move || {
            crate::kit::panic::install_panic_hook();
            info!("app_shell: panic hook reinstalled (overrides ratatui wrapper)");
        },
        (),
    );

    // 读取状态值（AcpStateSnapshot 非 Copy，用 .read()）
    let state = acp_state.read();
    let wizard_active = *wizard_active.read();
    let _popup_open = popup_kind.read().is_some();
    let _ = state; // AcpStateSnapshot 借用解除

    // 设置向导覆盖（最高优先级）；否则显示主布局 + 弹窗覆盖层。
    // 面板由 SessionColumn 放在消息流与输入区之间，不再作为根级浮层渲染。
    let palette_handle = hooks.use_atom(&PALETTE_ATOM);
    let palette = *palette_handle.read();

    // [Slice 1c] 高度断点（§11）：纯函数 layout_plan 按终端高度推导降级计划，
    // SessionColumn（session title / composer 钳制）与 StatusBar 消费结果。
    let (term_w, term_h) = hooks.use_terminal_size();
    let coordinator = hooks.use_atom(&atoms::COORDINATOR_ACTIVE);
    let board = hooks.use_atom(&crate::kit::board::BOARD);
    let mut plan = crate::kit::layout::layout_plan(term_h);
    if *coordinator.read() {
        plan.status_bar = if term_h < 12 {
            crate::kit::layout::StatusBarMode::Hidden
        } else {
            crate::kit::layout::StatusBarMode::Row1Only
        };
    }
    // [§3.1] 状态栏与后台任务栏同属 transcript 居中带——在 draw 期收窄，
    // 与 SessionColumn 内的消息区 / 输入区逐列对齐。
    let grid = GridSpec::grid_for(term_w);
    // 底部任务区的高度预算同时约束输入区：消息、输入与底部行共享终端高度。
    // 预算限制底部区域最多能占多少；输入区按**本帧**可确定的计划行数收紧。
    // [Why not 上一帧上报值] 底部区域的高度随计划/执行行数变化，读上一帧实际
    // 行数会让变高帧少扣一行，把 transcript 压到 3 行以下。这里与组件绘制消费
    // 同一份纯函数（同一批 atom），预算与当帧渲染一致。
    let display_rows = hooks.use_atom(&atoms::BG_DISPLAY);
    let cron_jobs_rows = hooks.use_atom(&atoms::CRON_JOBS);
    let cron_projection_rows = hooks.use_atom(&atoms::CRON_PROJECTION);
    let bridge_reset_rows = hooks.use_atom(&atoms::BRIDGE_RESET_COUNTER);
    let bottom_budget =
        crate::kit::bg_task_area::rows::bottom_area_budget(term_h, plan.status_bar.height());
    let bottom_budget = if *coordinator.read() {
        bottom_budget.saturating_sub(crate::kit::board::height(
            &board.read(),
            term_h,
            bottom_budget,
        ))
    } else {
        bottom_budget
    };
    // 同一时刻同时交给预算与绘制组件：完成 3s 缓冲的判定不会各读一次时钟。
    let bottom_now = peri_time::monotonic_now();
    let bottom_rows = crate::kit::bg_task_area::planned_bottom_rows(
        &display_rows.read(),
        &cron_projection_rows.read(),
        &cron_jobs_rows.read(),
        active_session_handle.read().as_str(),
        *bridge_reset_rows.read(),
        bottom_now,
        bottom_budget,
    );

    if wizard_active {
        element! {
            PaletteProvider(palette) {
                View(
                    flex_direction: Direction::Vertical,
                    width: Constraint::Fill(1),
                    height: Constraint::Fill(1),
                ) {
                    SetupWizard()
                }
            }
        }
    } else if setup_preflight_active && setup_phase.is_some() {
        let hint = if setup_phase == Some(atoms::SetupChatGptPhase::Login) {
            crate::i18n::tr("setup-chatgpt-login-hint")
        } else {
            crate::i18n::tr("setup-chatgpt-complete-model")
        };
        element! {
            PaletteProvider(palette) {
                View(flex_direction: Direction::Vertical, width: Constraint::Fill(1), height: Constraint::Fill(1)) {
                    PanelOverlay()
                    View(height: Constraint::Length(2)) {
                        Text(text: ratatui_kit::ratatui::widgets::Paragraph::new(hint))
                    }
                }
            }
        }
    } else {
        element! {
            PaletteProvider(palette) {
                View(
                    width: Constraint::Fill(1),
                    height: Constraint::Fill(1),
                ) {
                    View(
                        flex_direction: Direction::Vertical,
                        width: Constraint::Fill(1),
                        height: Constraint::Fill(1),
                    ) {
                        SessionColumn(plan: plan, bottom_rows: bottom_rows, term_h: term_h, grid: grid)
                        CenterBand(grid: grid) {
                            StatusBar(
                                hide_hints: matches!(plan.status_bar, crate::kit::layout::StatusBarMode::Row1Only),
                                hidden: matches!(plan.status_bar, crate::kit::layout::StatusBarMode::Hidden),
                            )
                        }
                        CenterBand(grid: grid) {
                            BgTaskArea(
                                max_width: grid.line_width() as usize,
                                // 预算后 atom 可能刚收到新快照。新增行留给下一帧，避免挤占 transcript。
                                max_height: bottom_rows,
                                now: Some(bottom_now),
                            )
                        }
                    }
                    // 图片预览浮层（T7）：与 PopupOverlay 同级、不参与 flex；
                    // 挂载在 PopupOverlay 之前（弹窗后绘制、覆盖其上），遮挡时
                    // 预览自身置 Idle（§7.5 隐藏语义），二者不会同时可见。
                    ImageOverlay()
                    PopupOverlay()
                }
            }
        }
    }
}
