//! slash/@mention popup 前缀更新。

use super::*;

#[test]
#[serial]
fn test_update_popup_prefix_slash_token_at_cursor() {
    crate::kit::atoms::init_atoms();
    reset_popup_atoms();
    let mut s = TextAreaState::default();
    s.insert_str("say /hel");
    popup::update_popup_prefix(&s);
    assert!(!*AT_MENTION_ACTIVE.state().read());
    assert!(*SLASH_HINT_ACTIVE.state().read());
    assert_eq!(SLASH_PREFIX.state().read().as_str(), "hel");
}

#[test]
#[serial]
fn test_update_popup_prefix_slash_with_space_disables_after_token() {
    crate::kit::atoms::init_atoms();
    reset_popup_atoms();
    let mut s = TextAreaState::default();
    s.insert_str("say /hel o");
    popup::update_popup_prefix(&s);
    assert!(!*SLASH_HINT_ACTIVE.state().read());
}

#[test]
#[serial]
fn test_update_popup_prefix_mention_trigger() {
    crate::kit::atoms::init_atoms();
    reset_popup_atoms();
    let mut s = TextAreaState::default();
    s.insert_str("see @auth");
    popup::update_popup_prefix(&s);
    assert!(*AT_MENTION_ACTIVE.state().read());
    assert_eq!(MENTION_PREFIX.state().read().as_str(), "auth");
}

#[test]
#[serial]
fn test_update_popup_prefix_mention_with_space_disables() {
    crate::kit::atoms::init_atoms();
    reset_popup_atoms();
    let mut s = TextAreaState::default();
    s.insert_str("see @auth service");
    popup::update_popup_prefix(&s);
    assert!(!*AT_MENTION_ACTIVE.state().read());
}
