//! 拖拽几何：缩放后继续拖拽必须按当前 hit 的世代写入。
//!
//! 条形位置与抓取偏移仍用按下时的快照；`layout_width` / 上界 / 偏移策略则取
//! 当前可见 hit。否则 limu 的 `ResetOnReflow` 会把旧世代的写入归零、滑块卡在起点。

use super::{MermaidBarDrag, drag_geometry};
use crate::kit::markdown::{MermaidFenceKey, MermaidMessageIdentity, MermaidMessageRef};
use crate::kit::mermaid::OffsetPolicy;
use crate::kit::message_area::hits::MermaidHScrollHit;
use peri_tui_components::scrollbar::HorizontalBar;

fn key(name: &str) -> MermaidFenceKey {
    MermaidFenceKey {
        message: MermaidMessageIdentity {
            session_id: "session".to_string(),
            message: MermaidMessageRef::Persistent(name.to_string()),
        },
        open_start: 0,
    }
}

fn bar() -> HorizontalBar {
    HorizontalBar::new(22, 40, 100, 0).expect("bar overflows")
}

fn hit(
    key: MermaidFenceKey,
    viewport: usize,
    max_offset: usize,
    layout_width: usize,
    offset_policy: OffsetPolicy,
) -> MermaidHScrollHit {
    MermaidHScrollHit {
        row_start: 0,
        row_end: 10,
        x_start: 0,
        x_end: 40,
        key,
        viewport,
        max_offset,
        layout_width,
        offset_policy,
        bar: Some(bar()),
        bar_row: Some(9),
    }
}

fn drag(
    key: MermaidFenceKey,
    viewport: usize,
    max_offset: usize,
    layout_width: usize,
    offset_policy: OffsetPolicy,
) -> MermaidBarDrag {
    MermaidBarDrag {
        key,
        x_start: 0,
        bar: bar(),
        grab: 2,
        viewport,
        max_offset,
        layout_width,
        offset_policy,
    }
}

#[test]
fn drag_uses_the_current_hit_geometry_after_a_reflow() {
    let key = key("m1");
    // 按下时 40 列视口；拖拽过程中窗口放大到 80 列并重排。
    let active = drag(key.clone(), 40, 20, 40, OffsetPolicy::ResetOnReflow);
    let hits = vec![hit(key, 80, 30, 80, OffsetPolicy::ResetOnReflow)];

    let geometry = drag_geometry(&active, &hits);
    assert_eq!(geometry.viewport, 80);
    assert_eq!(geometry.max_offset, 30);
    assert_eq!(geometry.layout_width, 80);
    assert_eq!(geometry.offset_policy, OffsetPolicy::ResetOnReflow);
}

#[test]
fn drag_falls_back_to_the_press_snapshot_without_a_live_hit() {
    let key = key("m1");
    let active = drag(key, 40, 20, 40, OffsetPolicy::ResetOnReflow);
    let geometry = drag_geometry(&active, &[]);
    assert_eq!(geometry.viewport, 40);
    assert_eq!(geometry.max_offset, 20);
    assert_eq!(geometry.layout_width, 40);
    assert_eq!(geometry.offset_policy, OffsetPolicy::ResetOnReflow);
}

#[test]
#[serial_test::serial]
fn a_stale_layout_width_resets_the_dragged_offset() {
    crate::kit::mermaid::reset_for_test();
    let key = key("m1");
    let policy = OffsetPolicy::ResetOnReflow;
    // 反例：沿用按下时的旧世代写入；下一次渲染按新世代读取时被归零（滑块卡在起点）。
    assert!(crate::kit::mermaid::set_h(&key, 8, 80, 110, 40, policy));
    assert_eq!(
        crate::kit::mermaid::h_offset_for(&key, 80, 110, 80, policy),
        0,
        "旧世代的写入会被 ResetOnReflow 清掉"
    );

    // 用当前 hit 的新世代写入：下一次渲染读到同一世代，偏移保留。
    assert!(crate::kit::mermaid::set_h(&key, 8, 80, 110, 80, policy));
    assert_eq!(
        crate::kit::mermaid::h_offset_for(&key, 80, 110, 80, policy),
        8
    );
}
