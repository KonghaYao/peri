//! 图片查看器接线层：协议清理门、鼠标路由与抢占/恢复目标。
//!
//! 保护点：
//! - 未验收的 Sixel 整片重绘路径默认关闭（不越权启用）；
//! - 查看器打开期间全屏消费鼠标（含缩放极限），关闭后消费一次松手；
//! - 审批/OAuth 等前景接管先取消手势再关闭，恢复目标原样交还；
//! - Esc 一次退出；第二次 Esc 不再命中查看器；
//! - 后端变化（resize/字体/协议）保留缩放并取消旧拖拽。

use std::sync::Arc;

use image::{DynamicImage, RgbaImage};
use ratatui_kit::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use serial_test::serial;

use super::*;
use crate::kit::image_viewer::model::{ReadingAnchorKey, ViewerFollow};
use crate::kit::image_viewer::state::ViewerGesture;

fn caps(graphics: GraphicsProtocol) -> TerminalCaps {
    TerminalCaps {
        graphics,
        ..TerminalCaps::default()
    }
}

fn solid(width: u32, height: u32) -> Arc<DynamicImage> {
    Arc::new(DynamicImage::ImageRgba8(RgbaImage::from_pixel(
        width,
        height,
        image::Rgba([40, 160, 90, 255]),
    )))
}

fn term() -> Rect {
    Rect::new(0, 0, 80, 24)
}

fn restore() -> RestoreTarget {
    RestoreTarget {
        follow: ViewerFollow::BrowseHistory,
        anchor: Some(ReadingAnchorKey {
            entry: "1:42".to_string(),
            row: 3,
        }),
        focused_entry: Some(1),
        input_focus: false,
    }
}

fn open_host(caps: TerminalCaps) -> ViewerHost {
    let mut host = ViewerHost::new();
    host.open_with_image_for_test(
        ViewerSourceId::File("/tmp/viewer-demo.png".to_string()),
        restore(),
        term(),
        (10, 20),
        caps,
        solid(800, 400),
    );
    host
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn down(column: u16, row: u16) -> MouseEvent {
    mouse(MouseEventKind::Down(MouseButton::Left), column, row)
}

fn up(column: u16, row: u16) -> MouseEvent {
    mouse(MouseEventKind::Up(MouseButton::Left), column, row)
}

fn is_consumed(outcome: ViewerPointer) -> bool {
    matches!(outcome.into_parts().0, EventResult::Consumed)
}

#[serial]
#[test]
fn sixel_repaint_path_is_not_enabled_by_default() {
    let default_sixel = SIXEL_REPAINT_VERIFIED;
    assert!(
        !default_sixel,
        "Sixel 整片重绘必须在真实终端验收后才可默认启用"
    );
    assert_eq!(
        gate_for(caps(GraphicsProtocol::Sixel), SIXEL_REPAINT_VERIFIED),
        ViewerGate::UnverifiedCleanup
    );
    assert_eq!(
        gate_for(caps(GraphicsProtocol::Sixel), true),
        ViewerGate::Enabled,
        "显式验收标记才允许启用"
    );
    assert_eq!(
        gate_for(caps(GraphicsProtocol::Kitty), false),
        ViewerGate::Enabled,
        "Kitty 沿用既有占位符自动清理路径"
    );
    assert_eq!(
        cleanup_gate(
            ViewerCleanup::Repaint,
            GraphicsProtocol::Sixel,
            KITTY_PLACEHOLDER_CLEANUP_VERIFIED,
            SIXEL_REPAINT_VERIFIED,
        ),
        ViewerCleanup::Nothing,
        "未验收时 Sixel 不得执行整片重绘"
    );
    assert_eq!(
        cleanup_gate(
            ViewerCleanup::Repaint,
            GraphicsProtocol::Sixel,
            KITTY_PLACEHOLDER_CLEANUP_VERIFIED,
            true,
        ),
        ViewerCleanup::Repaint
    );
    assert_eq!(
        cleanup_gate(
            ViewerCleanup::Automatic,
            GraphicsProtocol::Kitty,
            KITTY_PLACEHOLDER_CLEANUP_VERIFIED,
            SIXEL_REPAINT_VERIFIED,
        ),
        ViewerCleanup::Automatic
    );
}

#[serial]
#[test]
fn preempt_cancels_gesture_closes_and_swallows_release() {
    let mut host = open_host(caps(GraphicsProtocol::Kitty));
    let canvas = host.viewer.layout().expect("布局").canvas;
    assert!(is_consumed(host.mouse(&down(
        canvas.x.saturating_add(2),
        canvas.y.saturating_add(2)
    ))));
    assert!(
        matches!(host.gesture(), ViewerGesture::Panning { .. }),
        "画布内按下应开始拖拽"
    );

    let restored = host.preempt().expect("抢占应返回恢复目标");
    assert_eq!(restored, restore());
    assert!(!host.is_open(), "抢占必须关闭查看器");
    assert!(host.swallow_release_for_test());

    // 审批已接管：随后的松手被查看器消费，不会 click-through 到审批。
    assert!(is_consumed(host.mouse(&up(
        canvas.x.saturating_add(4),
        canvas.y.saturating_add(3)
    ))));
    assert!(!host.swallow_release_for_test(), "松手只消费一次");
    assert_eq!(host.preempt(), None, "重复抢占幂等");
}

#[serial]
#[test]
fn new_pointer_down_after_preempt_is_left_to_foreground() {
    let mut host = open_host(caps(GraphicsProtocol::Kitty));
    host.set_pointer_down_for_test();
    let _ = host.preempt();
    assert!(host.swallow_release_for_test());
    // 前景（审批）接收新的 Down：查看器不再拦截，也不吞掉那次松手。
    let outcome = host.mouse(&down(5, 5));
    assert!(!is_consumed(outcome), "前景的新手势必须放行");
    assert!(!host.swallow_release_for_test());
    assert!(!is_consumed(host.mouse(&up(5, 5))));
}

#[serial]
#[test]
fn close_button_and_mask_close_once_and_return_restore_target() {
    let mut host = open_host(caps(GraphicsProtocol::Kitty));
    let layout = host.viewer.layout().expect("布局");
    let close = layout.toolbar.close;
    let outcome = host.mouse(&down(close.x, close.y));
    let (result, restored) = outcome.into_parts();
    assert_eq!(result, EventResult::Consumed);
    assert_eq!(restored, Some(restore()));
    assert!(!host.is_open());
    assert!(host.swallow_release_for_test(), "关闭后松手必须被消费");
    let (result, _) = host.mouse(&up(close.x, close.y)).into_parts();
    assert_eq!(result, EventResult::Consumed);

    // 遮罩点击同样关闭并交还恢复目标。
    let mut host = open_host(caps(GraphicsProtocol::Kitty));
    let outcome = host.mouse(&down(0, 0));
    let (_, restored) = outcome.into_parts();
    assert_eq!(restored, Some(restore()));
}

#[serial]
#[test]
fn esc_closes_once_and_second_esc_is_ignored() {
    let mut host = open_host(caps(GraphicsProtocol::Kitty));
    let (result, restored) = host
        .key(&KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .into_parts();
    assert_eq!(result, EventResult::Consumed);
    assert_eq!(restored, Some(restore()));
    assert!(!host.is_open());
    let (result, restored) = host
        .key(&KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .into_parts();
    assert_eq!(result, EventResult::Ignored, "第二次 Esc 不再命中查看器");
    assert_eq!(restored, None);
}

#[serial]
#[test]
fn wheel_is_consumed_even_at_zoom_limit() {
    let mut host = open_host(caps(GraphicsProtocol::Kitty));
    let canvas = host.viewer.layout().expect("布局").canvas;
    let point = (canvas.x + 2, canvas.y + 2);
    for _ in 0..40 {
        assert!(is_consumed(host.mouse(&mouse(
            MouseEventKind::ScrollUp,
            point.0,
            point.1
        ))));
    }
    let percent = host.viewer.zoom_percent().expect("已打开应可缩放");
    assert!(percent <= 400, "缩放上限 400%：{percent}");
    for _ in 0..80 {
        assert!(is_consumed(host.mouse(&mouse(
            MouseEventKind::ScrollDown,
            point.0,
            point.1
        ))));
    }
    let percent = host.viewer.zoom_percent().expect("已打开应可缩放");
    assert!(percent >= 1, "缩小仍保持在适应尺寸以上：{percent}");
}

#[serial]
#[test]
fn keyboard_actions_apply_and_other_keys_are_swallowed() {
    let mut host = open_host(caps(GraphicsProtocol::Kitty));
    let before = host.viewer.zoom_percent().expect("缩放");
    assert!(is_consumed(
        host.key(&KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE))
    ));
    assert!(host.viewer.zoom_percent().expect("缩放") > before);
    assert!(is_consumed(
        host.key(&KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE))
    ));
    let fit = host.viewer.zoom_percent().expect("缩放");
    assert!(is_consumed(
        host.key(&KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE))
    ));
    assert_eq!(host.viewer.zoom_percent(), Some(fit), "未知按键不改变视图");
    assert!(host.is_open(), "未知按键不得关闭查看器");
}

#[serial]
#[test]
fn backend_change_keeps_zoom_and_cancels_drag() {
    let mut host = open_host(caps(GraphicsProtocol::Kitty));
    let canvas = host.viewer.layout().expect("布局").canvas;
    let _ = host.mouse(&down(canvas.x + 2, canvas.y + 2));
    // 放大到明显高于新画布的适应比例，才能观察“保留缩放”。
    for _ in 0..5 {
        host.viewer.zoom_in();
    }
    let before = host.viewer.zoom_percent().expect("缩放");
    assert!(before > 200, "夹具应先放大：{before}");
    let _ = host.sync_backend(
        Rect::new(0, 0, 100, 30),
        Some((10, 20)),
        caps(GraphicsProtocol::Kitty),
    );
    assert!(
        matches!(host.gesture(), ViewerGesture::Idle),
        "resize 必须取消旧拖拽"
    );
    let after = host.viewer.zoom_percent().expect("缩放");
    assert!(
        after.abs_diff(before) <= 2,
        "未触边界时 resize 保持缩放：before={before} after={after}"
    );
    assert_eq!(host.viewer.term_rect(), Rect::new(0, 0, 100, 30));
}

#[serial]
#[test]
fn sixel_open_request_is_denied_with_text_status() {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    NOTIFICATION.set(None);
    let mut host = ViewerHost::new();
    let _ = host.open_request(
        &ViewerOpenRequest {
            detail_owner: None,
            seq: 1,
            source: ViewerSourceId::File("/tmp/demo.png".to_string()),
            restore: restore(),
        },
        term(),
        Some((10, 20)),
        caps(GraphicsProtocol::Sixel),
    );
    assert!(!host.is_open(), "未验收的 Sixel 不得打开像素查看器");
    let message = {
        let state = NOTIFICATION.state();
        let guard = state.read();
        guard
            .as_ref()
            .map(|notification| notification.message.clone())
            .expect("应给出文字状态")
    };
    assert!(
        message.contains("verified"),
        "文字状态应说明清理路径未验收：{message}"
    );
    NOTIFICATION.set(None);
}

#[serial]
#[test]
#[serial]
fn session_reset_discards_open_request_and_restore() {
    crate::kit::atoms::init_atoms();
    BRIDGE_RESET_COUNTER.set(1);
    let mut host = open_host(caps(GraphicsProtocol::Kitty));
    let pending = ViewerOpenRequest {
        detail_owner: None,
        seq: 9,
        source: ViewerSourceId::File("/tmp/other.png".to_string()),
        restore: restore(),
    };
    host.sync_session(2, pending.seq);
    assert!(!host.is_open(), "会话边界关闭查看器");
    let _ = host.open_request(
        &pending,
        term(),
        Some((10, 20)),
        caps(GraphicsProtocol::Kitty),
    );
    assert!(!host.is_open(), "跨会话的旧请求不得在新会话重新打开");
    assert_eq!(host.viewer.gesture(), ViewerGesture::Idle);
}

/// 组件级挂载：请求槽 → effect 打开 → 根 post_component_draw 画出 OverlayFrame。
#[component]
fn ViewerHarness(mut hooks: Hooks) -> impl Into<AnyElement<'static>> {
    let host = use_host(&mut hooks);
    hooks.use_hook(|| ViewerDrawHook::new(host));
    mount(&mut hooks, host);
    // 挂在查看器绘制之后：记录每个完成帧，直到出现查看器标题（之后停止累积）。
    hooks.use_hook(|| OpenFrameProbe);
    element!(View(
        width: ratatui_kit::ratatui::layout::Constraint::Length(0),
        height: ratatui_kit::ratatui::layout::Constraint::Length(0),
    ))
}

/// 打开等待上限：几何同步最多需要 2 帧，留余量只用于诊断（不是靠加大帧数
/// 掩盖时序）。断言仍要求标题出现在前 [`OPEN_SETTLE_FRAMES`] 帧内。
const OPEN_WAIT_FRAMES: usize = 120;
const OPEN_SETTLE_FRAMES: usize = 2;

static FRAME_TRACE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// 逐帧捕获根缓冲文本（含像素协议符号），直到查看器标题出现。
struct OpenFrameProbe;

impl Hook for OpenFrameProbe {
    fn post_component_draw(&mut self, drawer: &mut ComponentDrawer) {
        let buf = drawer.buffer_mut();
        let area = buf.area;
        let text = (area.top()..area.bottom())
            .map(|y| {
                (area.left()..area.right())
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        let mut trace = FRAME_TRACE.lock().expect("frame trace lock");
        if trace
            .last()
            .is_some_and(|frame| frame.contains("Image viewer"))
        {
            return;
        }
        trace.push(text);
    }
}

fn buffer_contains(buf: &ratatui_kit::ratatui::buffer::Buffer, needle: &str) -> bool {
    (buf.area.top()..buf.area.bottom()).any(|y| {
        (buf.area.left()..buf.area.right())
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect::<String>()
            .contains(needle)
    })
}

#[serial]
#[test]
fn mounted_viewer_opens_from_request_and_draws_frame() {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    // 串行测试之间仍可能残留前景原子：查看器在接管态下会主动让路。
    *POPUP_KIND.state().write() = None;
    *ACTIVE_PANEL.state().write() = None;
    *HITL_PENDING.state().write() = None;
    *ASK_USER_PENDING.state().write() = None;
    *OAUTH_INFO.state().write() = None;
    WIZARD_ACTIVE.set(false);
    SETUP_PREFLIGHT.set(false);
    let saved_caps = *TERMINAL_CAPS.state().read();
    TERMINAL_CAPS.set(caps(GraphicsProtocol::Kitty));
    VIEWER_OPEN_REQUEST.set(None);
    VIEWER_RESTORE_RESULT.set(None);
    VIEWER_VISIBLE.set(false);
    VIEWER_SURFACE_AREA.set(None);
    NOTIFICATION.set(None);

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("viewer-mount.png");
    image::RgbaImage::from_pixel(40, 20, image::Rgba([90, 40, 200, 255]))
        .save(&path)
        .expect("png fixture");
    request_open(
        ViewerSourceId::File(path.to_string_lossy().into_owned()),
        RestoreTarget::default(),
    );

    FRAME_TRACE.lock().expect("frame trace lock").clear();
    let _ =
        ratatui_kit::test_util::render_frames(element!(ViewerHarness()), 80, 24, OPEN_WAIT_FRAMES);
    let trace = FRAME_TRACE.lock().expect("frame trace lock").clone();
    let opened_at = trace
        .iter()
        .position(|frame| frame.contains("Image viewer"));
    assert!(
        opened_at.is_some(),
        "在 {OPEN_WAIT_FRAMES} 帧内未打开查看器：effect 未消费请求或几何未同步。\n\
         visible={} request={:?} surface={:?} caps={:?}\n\
         最后一帧：\n{}",
        VIEWER_VISIBLE.get(),
        VIEWER_OPEN_REQUEST
            .state()
            .read()
            .as_ref()
            .map(|request| request.seq),
        VIEWER_SURFACE_AREA.get(),
        *TERMINAL_CAPS.state().read(),
        trace.last().map_or("<无帧>", String::as_str)
    );
    let opened_at = opened_at.expect("已确认存在");
    assert!(
        opened_at < OPEN_SETTLE_FRAMES,
        "查看器应在几何发布后的下一帧打开（≤ {OPEN_SETTLE_FRAMES} 帧），实际第 {} 帧",
        opened_at + 1
    );
    let frame = &trace[opened_at];
    assert!(
        frame.contains("viewer-mount.png"),
        "标题应显示图源文件名；第 {} 帧：\n{frame}",
        opened_at + 1
    );
    assert!(
        frame.contains("[×]"),
        "工具栏应绘制关闭动作（命中区同源）；第 {} 帧：\n{frame}",
        opened_at + 1
    );

    VIEWER_OPEN_REQUEST.set(None);
    VIEWER_RESTORE_RESULT.set(None);
    VIEWER_VISIBLE.set(false);
    VIEWER_SURFACE_AREA.set(None);
    NOTIFICATION.set(None);
    TERMINAL_CAPS.set(saved_caps);
}

/// Windows/CI 回归：查看器状态里的终端比当帧缓冲更大时（真实控制台尺寸、
/// resize 竞态或离屏渲染），绘制不得越界——先退化为安全文字层。
#[serial]
#[test]
fn draw_never_writes_outside_the_buffer() {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    let mut host = ViewerHost::new();
    host.open_with_image_for_test(
        ViewerSourceId::File("/tmp/oversized.png".to_string()),
        restore(),
        Rect::new(0, 0, 120, 30),
        (10, 20),
        caps(GraphicsProtocol::Kitty),
        solid(800, 400),
    );
    assert!(host.is_open());
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = ratatui_kit::ratatui::buffer::Buffer::empty(area);
    host.draw(&mut buf);
    assert!(
        !buffer_contains(&buf, "Image viewer"),
        "几何尚未同步时不画可能越界的 OverlayFrame"
    );
    let hint = crate::i18n::tr("image-viewer-close-hint");
    assert!(
        buffer_contains(&buf, &hint),
        "退化为安全文字层时仍保留关闭提示：{hint}"
    );
}

/// 退化态（< 40×12）：没有 ×/遮罩命中区，点击任意位置仍能关闭。
#[serial]
#[test]
fn degenerate_terminal_click_closes_viewer() {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    let mut host = ViewerHost::new();
    let small = Rect::new(0, 0, 20, 6);
    host.open_with_image_for_test(
        ViewerSourceId::File("/tmp/viewer-demo.png".to_string()),
        restore(),
        small,
        (10, 20),
        caps(GraphicsProtocol::Kitty),
        solid(80, 40),
    );
    assert!(host.viewer.layout().is_none(), "20×6 放不下外框与工具栏");
    let (result, restored) = host.mouse(&down(3, 2)).into_parts();
    assert_eq!(result, EventResult::Consumed);
    assert_eq!(restored, Some(restore()), "退化态点击关闭并交还恢复目标");
    assert!(!host.is_open());
    assert!(host.swallow_release_for_test(), "关闭后松手仍被消费");
}

/// 字体变化（列数不变、`cell_px` 改变）使旧编码帧失效，缩放保留。
#[serial]
#[test]
fn cell_pixel_change_invalidates_encoded_frame() {
    crate::kit::atoms::init_atoms();
    let mut host = open_host(caps(GraphicsProtocol::Kitty));
    let encoder = crate::kit::image_preview::InlineImageEncoder::for_caps(
        &caps(GraphicsProtocol::Kitty),
        Some((10, 20)),
    )
    .expect("Kitty 编码器");
    let encoded = Arc::new(
        encoder
            .encode_scaled((*solid(80, 40)).clone(), 8, 4)
            .expect("编码"),
    );
    host.viewer
        .install_encoded_for_test(encoded, Rect::new(10, 5, 8, 4));
    assert!(host.viewer.current_image().is_some());

    let restore = host.sync_backend(term(), Some((12, 24)), caps(GraphicsProtocol::Kitty));
    assert!(restore.is_none(), "查看器保持打开");
    assert!(
        host.viewer.current_image().is_none(),
        "字体变化后旧编码帧不得继续绘制"
    );
    // 适应比例随单元格像素重算（同一画布格数 → 不同像素尺寸），缩放仍在合法区间。
    let after = host.viewer.zoom_percent().expect("缩放");
    assert!(
        (1..=400).contains(&after),
        "缩放仍在适应…400% 区间：{after}"
    );
    assert!(host.is_open());
}

/// effect 抢占：审批/OAuth 到达时关闭查看器并交还恢复目标，
/// 前景 atom 保持待处理；抢占帧消费掉的打开请求不会在之后重新打开。
#[serial]
#[test]
fn effect_tick_preempts_for_approval_and_keeps_it_pending() {
    crate::kit::atoms::init_atoms();
    crate::i18n::init(Some("en"));
    let mut host = open_host(caps(GraphicsProtocol::Kitty));
    POPUP_KIND.set(Some(crate::kit::atoms::PopupKind::Hitl));
    HITL_PENDING.set(Some(crate::kit::acp_types::PendingInteraction {
        owner: Default::default(),
        request_id_json: "req-1".to_string(),
        payload: peri_acp_types::event_data::HitlPending {
            tool_name: "Bash".to_string(),
            tool_input: serde_json::json!({"command": "cargo test"}),
            batch: None,
        },
    }));
    OAUTH_INFO.set(Some(peri_acp_types::event_data::OauthNeeded {
        server_name: "srv".to_string(),
        auth_url: "https://example.com/oauth".to_string(),
    }));
    assert!(foreground_takeover());

    let session = BRIDGE_RESET_COUNTER.get();
    let outcome = host.tick(
        session,
        0,
        None,
        true,
        term(),
        Some((10, 20)),
        caps(GraphicsProtocol::Kitty),
    );
    assert!(!host.is_open(), "前景到达时必须关闭查看器");
    assert_eq!(outcome.restore, Some(restore()), "恢复目标原样交还");
    assert_eq!(
        POPUP_KIND.get(),
        Some(crate::kit::atoms::PopupKind::Hitl),
        "查看器不得清除审批弹窗状态"
    );
    assert!(HITL_PENDING.state().read().is_some(), "审批保持待处理");
    assert!(OAUTH_INFO.state().read().is_some(), "OAuth 保持待处理");

    // 抢占帧到达的打开请求同样被消费：审批结束后不会补开旧图。
    let request = ViewerOpenRequest {
        detail_owner: None,
        seq: 1,
        source: ViewerSourceId::File("/tmp/late.png".to_string()),
        restore: RestoreTarget::default(),
    };
    let _ = host.tick(
        session,
        1,
        Some(&request),
        true,
        term(),
        Some((10, 20)),
        caps(GraphicsProtocol::Kitty),
    );
    let _ = host.tick(
        session,
        1,
        Some(&request),
        false,
        term(),
        Some((10, 20)),
        caps(GraphicsProtocol::Kitty),
    );
    assert!(!host.is_open(), "抢占期间到达的旧请求不再打开");

    POPUP_KIND.set(None);
    HITL_PENDING.set(None);
    OAUTH_INFO.set(None);
}

#[test]
#[serial]
fn child_viewer_remains_only_over_its_originating_panel_and_preserves_main_focus() {
    use crate::app::panel_types::PanelKind;
    crate::kit::atoms::init_atoms();
    let detail = Some(PanelKind::SubAgentDetail);
    assert!(!panel_takes_over(Some("child"), detail, Some("child")));
    assert!(panel_takes_over(Some("child"), detail, Some("other")));
    assert!(panel_takes_over(Some("child"), None, Some("child")));
    assert!(panel_takes_over(None, detail, Some("child")));
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("child.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([20, 30, 40, 255]))
        .save(&file)
        .unwrap();
    let request = ViewerOpenRequest {
        detail_owner: Some("child".into()),
        seq: 3,
        source: ViewerSourceId::File(file.to_str().unwrap().to_owned()),
        restore: RestoreTarget::default(),
    };
    let mut host = ViewerHost::new();
    host.open_request(
        &request,
        term(),
        Some((10, 20)),
        caps(GraphicsProtocol::Kitty),
    );
    assert!(host.is_open());
    assert!(
        host.close_inner().is_none(),
        "child viewer must never apply its slot to the main timeline"
    );
}
