//! 查看器布局与命中身份：外框居中、画布居中、动作可点击且身份稳定。

use ratatui::layout::Rect;

use super::*;

fn chrome() -> ViewerChrome {
    ViewerChrome {
        title: "demo".to_string(),
        zoom_out: "-".to_string(),
        percent: "100%".to_string(),
        zoom_in: "+".to_string(),
        fit: "Fit".to_string(),
        close: "x".to_string(),
    }
}

#[test]
fn frame_is_near_fullscreen_and_centered() {
    let term = Rect::new(0, 0, 80, 24);
    let (frame, canvas) = frame_and_canvas(term).expect("应有几何");
    assert_eq!(frame, Rect::new(2, 1, 76, 22));
    assert_eq!(canvas, Rect::new(3, 2, 74, 18));
    // 画布完全落在外框内区；画布底边到外框下边框之间是间隔 + 工具栏。
    assert!(canvas.x > frame.x && canvas.right() < frame.right());
    assert_eq!(frame.bottom() - canvas.bottom(), 3);

    // 窄窗口仍使用近全屏画布（只留 2 列/1 行边距）。
    let narrow = Rect::new(0, 0, 40, 12);
    let (frame, canvas) = frame_and_canvas(narrow).expect("40×12 仍可显示");
    assert_eq!(frame, Rect::new(2, 1, 36, 10));
    assert_eq!(canvas.width, 34);
}

#[test]
fn layout_rejects_terminals_too_small_for_frame_and_toolbar() {
    assert_eq!(frame_and_canvas(Rect::new(0, 0, 39, 12)), None);
    assert_eq!(frame_and_canvas(Rect::new(0, 0, 40, 11)), None);
    assert!(layout(Rect::new(0, 0, 40, 12), &chrome()).is_some());
}

#[test]
fn toolbar_actions_have_stable_identity_and_do_not_overlap_canvas() {
    let term = Rect::new(0, 0, 80, 24);
    let layout = layout(term, &chrome()).expect("布局");
    let toolbar = layout.toolbar;
    assert_eq!(toolbar.row, 21);
    assert_eq!(toolbar.zoom_out, Rect::new(27, 21, 3, 1));
    assert_eq!(toolbar.percent, Rect::new(32, 21, 4, 1));
    assert_eq!(toolbar.zoom_in, Rect::new(38, 21, 3, 1));
    assert_eq!(toolbar.fit, Rect::new(43, 21, 5, 1));
    assert_eq!(toolbar.close, Rect::new(50, 21, 3, 1));
    for rect in [
        toolbar.zoom_out,
        toolbar.percent,
        toolbar.zoom_in,
        toolbar.fit,
        toolbar.close,
    ] {
        assert!(rect.top() > layout.canvas.bottom(), "工具栏不得压住画布");
        assert!(rect.right() <= layout.frame.right());
    }

    assert_eq!(
        hit(&layout, toolbar.zoom_out.x, toolbar.row),
        ViewerHit::Action(ViewerAction::ZoomOut)
    );
    assert_eq!(
        hit(&layout, toolbar.zoom_in.x, toolbar.row),
        ViewerHit::Action(ViewerAction::ZoomIn)
    );
    assert_eq!(
        hit(&layout, toolbar.fit.x, toolbar.row),
        ViewerHit::Action(ViewerAction::Fit)
    );
    assert_eq!(
        hit(&layout, toolbar.close.x, toolbar.row),
        ViewerHit::Action(ViewerAction::Close)
    );
    // 缩放比例是状态标签，不是动作。
    assert_eq!(
        hit(&layout, toolbar.percent.x, toolbar.row),
        ViewerHit::Percent
    );
}

#[test]
fn hit_distinguishes_canvas_chrome_mask_and_outside() {
    let term = Rect::new(0, 0, 80, 24);
    let layout = layout(term, &chrome()).expect("布局");
    assert_eq!(hit(&layout, 10, 10), ViewerHit::Canvas);
    assert_eq!(hit(&layout, 2, 1), ViewerHit::Chrome);
    assert_eq!(hit(&layout, 0, 0), ViewerHit::Mask);
    assert_eq!(hit(&layout, 79, 23), ViewerHit::Mask);
    assert_eq!(hit(&layout, 80, 10), ViewerHit::None);
}

#[test]
fn action_text_shares_bracket_format_with_rendering() {
    let chrome = chrome();
    assert_eq!(action_text(&chrome, ViewerAction::ZoomOut), "[-]");
    assert_eq!(action_text(&chrome, ViewerAction::ZoomIn), "[+]");
    assert_eq!(action_text(&chrome, ViewerAction::Fit), "[Fit]");
    assert_eq!(action_text(&chrome, ViewerAction::Close), "[x]");
}

#[test]
fn toolbar_degrades_to_zero_width_when_labels_exceed_inner_width() {
    // 40 列时内区 36 列；把适应标签拉长到放不下，超出的段不可命中。
    let term = Rect::new(0, 0, 40, 12);
    let mut chrome = chrome();
    chrome.fit = "a very long fit label".to_string();
    let layout = layout(term, &chrome).expect("布局仍返回外框/画布");
    assert_eq!(layout.toolbar.fit.width, 0);
    for x in 3..37 {
        assert_ne!(
            hit(&layout, x, layout.toolbar.row),
            ViewerHit::Action(ViewerAction::Fit),
            "零宽动作不得产生命中"
        );
    }
}
