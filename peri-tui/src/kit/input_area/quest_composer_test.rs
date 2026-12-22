use super::*;

fn target(id: &str, answer: &str) -> quest::ReplyTarget {
    quest::ReplyTarget {
        session: "demo".into(),
        epoch: 1,
        quote: quest::Quote::new(id, "最初的问题", Some(answer)),
    }
}

fn reset() {
    super::super::reset_submit_side_effect_state();
    quest::REPLY.set(None);
    quest::DRAFTS.set(Default::default());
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
