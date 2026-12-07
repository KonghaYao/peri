use super::{AnimationGate, should_tick_animation};

fn gate(
    loading: bool,
    footer_visible: bool,
    subagent_detail_visible: bool,
    plugin_search_cursor_visible: bool,
) -> AnimationGate {
    AnimationGate {
        loading,
        footer_visible,
        subagent_detail_visible,
        plugin_search_cursor_visible,
    }
}

#[test]
fn idle_without_visible_animation_does_not_tick() {
    assert!(!should_tick_animation(AnimationGate::default()));
}

#[test]
fn loading_with_visible_footer_ticks() {
    assert!(should_tick_animation(gate(true, true, false, false)));
}

#[test]
fn stale_loading_without_visible_animation_does_not_tick() {
    // loading 未复位也不能把状态 bug 放大成持续 10Hz 整树重绘；
    // 复位本身由 turn/notifier 的既有路径负责。
    assert!(!should_tick_animation(gate(true, false, false, false)));
}

#[test]
fn footer_flag_without_loading_does_not_tick() {
    // MessageArea 的可见性标记可能滞后一帧；idle 时不得因残留标记起跳。
    assert!(!should_tick_animation(gate(false, true, false, false)));
}

#[test]
fn subagent_detail_animation_ticks_when_footer_is_hidden() {
    assert!(should_tick_animation(gate(false, false, true, false)));
    assert!(should_tick_animation(gate(true, false, true, false)));
}

#[test]
fn plugin_search_cursor_ticks_when_footer_is_hidden() {
    assert!(should_tick_animation(gate(false, false, false, true)));
}
