use super::*;
use ratatui_kit::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

fn target(id: &str, answer: &str) -> quest::ReplyTarget {
    quest::ReplyTarget {
        session: "demo".into(),
        epoch: 1,
        quote: quest::Quote::new(id, "最初的问题", Some(answer)),
    }
}

fn reset() {
    super::super::reset_submit_side_effect_state();
    quest::cancel_reply();
    quest::REPLY.set(None);
    quest::DRAFTS.set(Default::default());
    quest::REPLY_SENT.set((0, String::new()));
    quest::composer::SWITCHING.set(false);
}

#[test]
#[serial_test::serial]
fn each_destination_owns_its_editor_history_uploads_and_plugins() {
    reset();
    let mut drafts = Drafts::default();
    let mut editor = TextAreaState::default();
    editor.insert_str("新任务");
    editor.cursor = 1;
    editor.selection_start = Some(2);
    let image = atoms::PendingAttachment::image("image/png", "AQID");
    atoms::PENDING_ATTACHMENTS.set(vec![image.clone()]);
    atoms::PENDING_PLUGIN_SELECTIONS.set(vec![PluginSelection::new("normal")]);
    let original = target("Q1", "初次回答");
    drafts.switch(&mut editor, Some(original.clone()));
    assert!(editor.is_empty());
    assert!(!editor.undo());
    assert!(atoms::PENDING_ATTACHMENTS.state().read().is_empty());
    assert!(atoms::PENDING_PLUGIN_SELECTIONS.state().read().is_empty());
    editor.insert_str("第一条");
    editor.insert_str("继续");
    atoms::PENDING_PLUGIN_SELECTIONS.set(vec![PluginSelection::new("reply")]);
    drafts.switch(&mut editor, Some(target("Q2", "另一条回答")));
    assert!(editor.is_empty());
    assert!(quest::DRAFTS.state().read().contains("Q1"));
    drafts.switch(&mut editor, Some(target("Q1", "晚到的回答")));
    assert_eq!(drafts.active, Some(original));
    assert_eq!(editor.text, "第一条继续");
    assert!(editor.undo());
    assert_eq!(editor.text, "第一条");
    assert_eq!(
        atoms::PENDING_PLUGIN_SELECTIONS.state().read()[0].plugin_id,
        "reply"
    );
    drafts.switch(&mut editor, None);
    assert_eq!(editor.text, "新任务");
    assert_eq!((editor.cursor, editor.selection_start), (1, Some(2)));
    assert_eq!(*atoms::PENDING_ATTACHMENTS.state().read(), [image]);
    assert_eq!(
        atoms::PENDING_PLUGIN_SELECTIONS.state().read()[0].plugin_id,
        "normal"
    );
    reset();
}

#[test]
#[serial_test::serial]
fn takeback_restores_complete_reply_without_overwriting_either_draft() {
    reset();
    let mut drafts = Drafts::default();
    let mut editor = TextAreaState::default();
    editor.insert_str("尚未提交的新任务");
    let original = target("Q1", "引用");
    drafts.switch(&mut editor, Some(original.clone()));
    editor.insert_str("更新的草稿");
    let wire = original.quote.wire("撤回的追问");
    let image = atoms::PendingAttachment::image("image/png", "AQID");
    let input = UserInput {
        input_id: "returned".into(),
        original_draft: "撤回的追问".into(),
        content: steer_state::content_with_attachments(&wire, std::slice::from_ref(&image)),
        plugin_selections: vec![PluginSelection::new("alpha")],
    };
    drafts.recover(
        &mut editor,
        quest::reply_quote(&wire),
        Draft::recovered(input),
    );
    assert_eq!(editor.take_text(), "更新的草稿");
    drafts.switch(&mut editor, None);
    assert_eq!(editor.text, "尚未提交的新任务");
    assert!(quest::DRAFTS.state().read().contains("Q1"));
    drafts.switch(&mut editor, Some(original));
    assert_eq!(editor.text, "撤回的追问");
    assert_eq!(*atoms::PENDING_ATTACHMENTS.state().read(), [image]);
    assert_eq!(
        atoms::PENDING_PLUGIN_SELECTIONS.state().read()[0].plugin_id,
        "alpha"
    );
    reset();
}

#[test]
#[serial_test::serial]
fn cancel_after_a_sent_reply_restores_the_normal_draft_without_parking_an_empty_reply() {
    reset();
    let mut drafts = Drafts::default();
    let mut editor = TextAreaState::default();
    editor.insert_str("新任务草稿");
    let quote = target("Q1", "回答");
    quest::REPLY.set(Some(quote.clone()));
    drafts.switch(&mut editor, Some(quote.clone()));
    assert!(editor.is_empty());
    editor.insert_str("追问");
    assert_eq!(editor.take_text(), "追问");
    quest::reply_sent("Q1");
    assert_eq!(quest::REPLY.state().read().as_ref(), Some(&quote));
    assert_eq!(drafts.active.as_ref(), Some(&quote));
    assert!(editor.is_empty());

    quest::cancel_reply();
    assert!(quest::REPLY.state().read().is_none());
    drafts.switch(&mut editor, None);
    assert_eq!(drafts.active, None);
    assert_eq!(editor.text, "新任务草稿");
    assert!(quest::DRAFTS.state().read().is_empty());
    reset();
}

#[test]
#[serial_test::serial]
fn sent_reply_stays_active_across_quest_switches_until_cancel_parks_the_follow_up() {
    reset();
    let mut drafts = Drafts::default();
    let mut editor = TextAreaState::default();
    editor.insert_str("新任务草稿");
    let first = target("Q1", "首次回答");
    quest::REPLY.set(Some(first.clone()));
    drafts.switch(&mut editor, Some(first.clone()));
    assert!(editor.is_empty());
    editor.insert_str("第一次追问");
    assert_eq!(editor.take_text(), "第一次追问");
    quest::reply_sent("Q1");
    assert_eq!(quest::REPLY.state().read().as_ref(), Some(&first));
    assert_eq!(drafts.active.as_ref(), Some(&first));
    assert_eq!(quest::REPLY_SENT.state().read().1, "Q1");
    assert_eq!(quest::REPLY_SENT.state().read().0, 1);
    assert!(editor.is_empty());

    let second = target("Q2", "第二次回答");
    quest::REPLY.set(Some(second.clone()));
    drafts.switch(&mut editor, Some(second.clone()));
    assert_eq!(drafts.active.as_ref(), Some(&second));
    assert!(editor.is_empty());
    assert!(
        !quest::DRAFTS.state().read().contains("Q1"),
        "已发送的空草稿不停放"
    );
    editor.insert_str("Q2 草稿");
    quest::REPLY.set(Some(first.clone()));
    drafts.switch(&mut editor, Some(first.clone()));
    assert_eq!(drafts.active.as_ref(), Some(&first));
    assert_eq!(quest::REPLY.state().read().as_ref(), Some(&first));
    assert!(editor.is_empty());
    assert!(quest::DRAFTS.state().read().contains("Q2"));
    assert!(!quest::DRAFTS.state().read().contains("Q1"));

    editor.insert_str("尚未发送的追问");
    quest::cancel_reply();
    assert!(quest::REPLY.state().read().is_none());
    drafts.switch(&mut editor, None);
    assert_eq!(drafts.active, None);
    assert_eq!(editor.text, "新任务草稿");
    assert!(quest::DRAFTS.state().read().contains("Q1"));
    assert!(quest::DRAFTS.state().read().contains("Q2"));

    quest::REPLY.set(Some(first.clone()));
    drafts.switch(&mut editor, Some(first.clone()));
    assert_eq!(editor.text, "尚未发送的追问");
    assert_eq!(drafts.active.as_ref(), Some(&first));
    drafts.switch(&mut editor, None);
    assert_eq!(editor.text, "新任务草稿");
    reset();
}

#[test]
#[serial_test::serial]
fn new_quest_binding_switches_to_reply_and_escape_or_click_restores_normal_state() {
    reset();
    let old_session = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let old_epoch = atoms::BRIDGE_RESET_COUNTER.get();
    let old_popup = *atoms::POPUP_KIND.state().read();
    let old_mention = *atoms::AT_MENTION_ACTIVE.state().read();
    let old_slash = *atoms::SLASH_HINT_ACTIVE.state().read();
    atoms::ACTIVE_SESSION_ID.set("demo".to_owned());
    atoms::BRIDGE_RESET_COUNTER.set(1);
    *atoms::POPUP_KIND.state().write() = None;
    *atoms::AT_MENTION_ACTIVE.state().write() = false;
    *atoms::SLASH_HINT_ACTIVE.state().write() = false;

    let mut drafts = Drafts::default();
    let mut editor = TextAreaState::default();
    let quote = quest::Quote::new("Q1", "第一个问题", None);

    quest::bind_new_quest("demo", 2, quote.clone());
    quest::bind_new_quest("other", 1, quote.clone());
    assert!(quest::REPLY.state().read().is_none());
    assert!(!quest::composer::SWITCHING.get());

    quest::bind_new_quest("demo", 1, quote.clone());
    let bound = quest::REPLY
        .state()
        .read()
        .clone()
        .expect("新 Quest 应绑定");
    assert!(quest::is_pending_new(&bound));
    assert!(quest::composer::SWITCHING.get());
    drafts.switch(&mut editor, Some(bound.clone()));
    quest::composer::SWITCHING.set(false);
    assert_eq!(drafts.active.as_ref(), Some(&bound));
    assert!(editor.is_empty());

    editor.insert_str("未发送的追问");
    let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(handle_cancel_event(&esc, None, drafts.active.as_ref()));
    assert!(quest::REPLY.state().read().is_none());
    assert!(!quest::is_pending_new(&bound));
    assert!(quest::composer::SWITCHING.get());
    drafts.switch(&mut editor, None);
    quest::composer::SWITCHING.set(false);
    assert!(drafts.active.is_none());
    assert!(editor.is_empty());
    assert!(quest::DRAFTS.state().read().contains("Q1"));

    quest::bind_new_quest("demo", 1, quote.clone());
    let rebound = quest::REPLY.state().read().clone().expect("重新绑定");
    drafts.switch(&mut editor, Some(rebound.clone()));
    quest::composer::SWITCHING.set(false);
    let hit = Rect::new(10, 3, 6, 1);
    let click = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 12,
        row: 3,
        modifiers: KeyModifiers::NONE,
    });
    assert!(handle_cancel_event(
        &click,
        Some(hit),
        drafts.active.as_ref()
    ));
    assert!(quest::REPLY.state().read().is_none());
    assert!(!quest::is_pending_new(&rebound));
    drafts.switch(&mut editor, None);
    quest::composer::SWITCHING.set(false);
    assert!(drafts.active.is_none());

    quest::bind_new_quest("demo", 1, quote);
    let rolled = quest::REPLY.state().read().clone().expect("回滚前绑定");
    drafts.switch(&mut editor, Some(rolled.clone()));
    quest::composer::SWITCHING.set(false);
    // 单元测试进程未开启 Quest，直接验证回滚时的释放判断（启用路径见提交集成用例）。
    drafts.release_new_quest_for("[Q1] 第一个问题");
    assert!(quest::REPLY.state().read().is_none());
    assert!(!quest::is_pending_new(&rolled));
    assert!(quest::composer::SWITCHING.get());
    drafts.switch(&mut editor, None);
    quest::composer::SWITCHING.set(false);
    assert!(drafts.active.is_none());

    *atoms::POPUP_KIND.state().write() = old_popup;
    *atoms::AT_MENTION_ACTIVE.state().write() = old_mention;
    *atoms::SLASH_HINT_ACTIVE.state().write() = old_slash;
    atoms::ACTIVE_SESSION_ID.set(old_session);
    atoms::BRIDGE_RESET_COUNTER.set(old_epoch);
    reset();
}

#[test]
#[serial_test::serial]
fn select_reply_clears_pending_new_binding() {
    reset();
    let old_session = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let old_epoch = atoms::BRIDGE_RESET_COUNTER.get();
    atoms::ACTIVE_SESSION_ID.set("demo".to_owned());
    atoms::BRIDGE_RESET_COUNTER.set(1);
    let pending_quote = quest::Quote::new("Q1", "刚创建", None);
    quest::bind_new_quest("demo", 1, pending_quote);
    let bound = quest::REPLY
        .state()
        .read()
        .clone()
        .expect("新 Quest 应绑定");
    assert!(quest::is_pending_new(&bound));

    let selected = quest::Quote::new("Q2", "已有任务", None);
    quest::select_reply("demo", 1, selected.clone());
    assert!(!quest::is_pending_new(&bound));
    assert_eq!(
        quest::REPLY.state().read().as_ref().map(|r| &r.quote),
        Some(&selected)
    );
    assert!(quest::composer::SWITCHING.get());

    atoms::ACTIVE_SESSION_ID.set(old_session);
    atoms::BRIDGE_RESET_COUNTER.set(old_epoch);
    reset();
}

#[test]
#[serial_test::serial]
fn cancel_button_or_escape_clears_only_the_current_sent_reply_target() {
    reset();
    let old_popup = *atoms::POPUP_KIND.state().read();
    let old_mention = *atoms::AT_MENTION_ACTIVE.state().read();
    let old_slash = *atoms::SLASH_HINT_ACTIVE.state().read();
    *atoms::POPUP_KIND.state().write() = None;
    *atoms::AT_MENTION_ACTIVE.state().write() = false;
    *atoms::SLASH_HINT_ACTIVE.state().write() = false;

    let quote = target("Q1", "回答");
    let hit = Rect::new(10, 3, 6, 1);
    let click = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 12,
        row: 3,
        modifiers: KeyModifiers::NONE,
    });
    let outside = Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    });
    let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    quest::REPLY.set(Some(quote.clone()));
    quest::reply_sent("Q1");
    assert_eq!(quest::REPLY.state().read().as_ref(), Some(&quote));
    assert!(!handle_cancel_event(&outside, Some(hit), Some(&quote)));
    assert!(!handle_cancel_event(&enter, None, Some(&quote)));
    assert_eq!(quest::REPLY.state().read().as_ref(), Some(&quote));

    let other = target("Q2", "其它");
    quest::REPLY.set(Some(other.clone()));
    assert!(!handle_cancel_event(&esc, None, Some(&quote)));
    assert_eq!(quest::REPLY.state().read().as_ref(), Some(&other));
    *atoms::POPUP_KIND.state().write() = Some(atoms::PopupKind::Confirm);
    assert!(!handle_cancel_event(&esc, None, Some(&other)));
    assert_eq!(quest::REPLY.state().read().as_ref(), Some(&other));
    *atoms::POPUP_KIND.state().write() = None;

    quest::REPLY.set(Some(quote.clone()));
    quest::reply_sent("Q1");
    assert!(handle_cancel_event(&click, Some(hit), Some(&quote)));
    assert!(quest::REPLY.state().read().is_none());
    assert!(quest::composer::SWITCHING.get());

    quest::composer::SWITCHING.set(false);
    quest::REPLY.set(Some(quote.clone()));
    quest::reply_sent("Q1");
    assert!(handle_cancel_event(&esc, None, Some(&quote)));
    assert!(quest::REPLY.state().read().is_none());

    *atoms::POPUP_KIND.state().write() = old_popup;
    *atoms::AT_MENTION_ACTIVE.state().write() = old_mention;
    *atoms::SLASH_HINT_ACTIVE.state().write() = old_slash;
    reset();
}
