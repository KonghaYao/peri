//! 消息导航按键决策（`plan_message_nav`）的回归：生产 handler 的 Tab/Enter
//! 分支只经由该纯函数决定动作，因此这里的断言覆盖了 `register_keyboard_nav`
//! 的内部分派。
//!
//! [残余缺口] `ratatui-kit` 没有公开事件 dispatch 入口（`Tree` 不对外），闭包
//! 注册本身无法在单测里触发：这里锁定「键 → 计划」的决策，不覆盖「handler 是否
//! 真的调用了该计划」。后者由代码结构（两条分支共用同一调用点）与静态审阅保证。

use super::super::render::{ImageLineInfo, InlineImagePlacement};
use super::super::vm_cache_slot::VmCacheSlot;
use super::{ImageActionKey, MessageNavPlan, TranscriptAction, action_sequence, plan_message_nav};
use crate::kit::image_viewer::ViewerSourceId;
use ratatui_kit::crossterm::event::KeyCode;

fn label(logical_idx: usize, image_ordinal: usize, source: &str) -> ImageLineInfo {
    ImageLineInfo {
        logical_idx,
        image_ordinal,
        path: String::new(),
        managed: false,
        size_text: String::new(),
        inline: Some(InlineImagePlacement::status_label(
            40,
            4,
            "label".to_string(),
            ViewerSourceId::File(source.to_string()),
        )),
    }
}

fn cache() -> VmCacheSlot {
    let mut cache = VmCacheSlot {
        content_hash: 42,
        ..VmCacheSlot::default()
    };
    // 第一张图 line 0，第二张 line 6；@image meta 行（inline=None）不参与。
    cache.entry.artifacts.image_lines = vec![
        label(0, 0, "/tmp/a.png"),
        ImageLineInfo {
            logical_idx: 3,
            image_ordinal: 1,
            path: "/tmp/meta.png".to_string(),
            managed: false,
            size_text: "1 KB".to_string(),
            inline: None,
        },
        label(6, 2, "/tmp/b.png"),
    ];
    cache
}

fn sequence() -> Vec<TranscriptAction> {
    action_sequence(2, &cache())
}

#[test]
fn tab_cycles_through_document_order_and_wraps() {
    let seq = sequence();
    assert_eq!(
        seq,
        vec![
            TranscriptAction::Image(ImageActionKey {
                slot_index: 2,
                vm_hash: 42,
                ordinal: 0,
            }),
            TranscriptAction::Image(ImageActionKey {
                slot_index: 2,
                vm_hash: 42,
                ordinal: 2,
            }),
        ],
        "只有带放置的图片进入序列（meta 行不参与），按逻辑行排序"
    );

    let first = plan_message_nav(KeyCode::Tab, Some(2), None, &seq);
    assert_eq!(
        first,
        MessageNavPlan::Select {
            slot: 2,
            action: seq[0]
        },
        "首次 Tab 选中第一项"
    );
    let second = plan_message_nav(KeyCode::Tab, Some(2), Some((2, seq[0])), &seq);
    assert_eq!(
        second,
        MessageNavPlan::Select {
            slot: 2,
            action: seq[1]
        },
        "再次 Tab 前进到第二项"
    );
    assert_eq!(
        plan_message_nav(KeyCode::Tab, Some(2), Some((2, seq[1])), &seq),
        MessageNavPlan::Select {
            slot: 2,
            action: seq[0]
        },
        "末项之后回绕到首项"
    );
}

#[test]
fn tab_requires_focus_and_actions() {
    let seq = sequence();
    assert_eq!(
        plan_message_nav(KeyCode::Tab, None, None, &seq),
        MessageNavPlan::Ignore,
        "无焦点条目时 Tab 放行给输入区"
    );
    assert_eq!(
        plan_message_nav(KeyCode::Tab, Some(2), None, &[]),
        MessageNavPlan::Ignore,
        "条目内没有可打开动作时放行"
    );
    // 选择属于另一个条目时从头开始，而不是沿用旧序号。
    assert_eq!(
        plan_message_nav(KeyCode::Tab, Some(9), Some((2, seq[1])), &seq),
        MessageNavPlan::Select {
            slot: 9,
            action: seq[0]
        }
    );
}

#[test]
fn enter_opens_only_the_selected_action_of_the_focused_entry() {
    let seq = sequence();
    assert_eq!(
        plan_message_nav(KeyCode::Enter, Some(2), Some((2, seq[1])), &seq),
        MessageNavPlan::OpenImage {
            slot: 2,
            action: seq[1]
        },
        "Enter 打开当前选中的图片"
    );
    assert_eq!(
        plan_message_nav(
            KeyCode::Enter,
            Some(2),
            Some((2, TranscriptAction::Mermaid(0))),
            &seq
        ),
        MessageNavPlan::OpenMermaid { slot: 2, index: 0 },
        "Mermaid 选中项走详情打开"
    );
    assert_eq!(
        plan_message_nav(KeyCode::Enter, Some(2), None, &seq),
        MessageNavPlan::Ignore,
        "没有选中项时 Enter 回到折叠/提交语义"
    );
    assert_eq!(
        plan_message_nav(KeyCode::Enter, Some(2), Some((9, seq[0])), &seq),
        MessageNavPlan::Ignore,
        "选中项属于别的条目时不打开"
    );
    assert_eq!(
        plan_message_nav(KeyCode::Enter, None, Some((2, seq[0])), &seq),
        MessageNavPlan::Ignore,
        "焦点已离开消息区时不打开"
    );
}

#[test]
fn non_target_keys_are_ignored() {
    let seq = sequence();
    for code in [
        KeyCode::Char(' '),
        KeyCode::Char('a'),
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Up,
        KeyCode::Esc,
    ] {
        assert_eq!(
            plan_message_nav(code, Some(2), Some((2, seq[0])), &seq),
            MessageNavPlan::Ignore,
            "{code:?} 不属于消息导航分派"
        );
    }
}
