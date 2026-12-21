use std::sync::Arc;

use super::*;
use crate::messages::BaseMessage;
use crate::session::FrozenContext;

fn session_with(messages: Vec<BaseMessage>) -> Arc<Session> {
    let session = Session::new(Arc::from("/unused"), FrozenContext::builder().build(), None);
    session.transcript().write().append_batch(messages);
    session
}

#[test]
fn raw_output_keeps_envelope_text_and_uses_latest_visible_ai() {
    let session = session_with(vec![
        BaseMessage::ai("<workflow-result>wrapped</workflow-result>"),
        BaseMessage::ai("plain latest"),
    ]);
    assert_eq!(
        extract_output_for(&session, OutputMode::Raw),
        "plain latest"
    );
    assert_eq!(
        extract_output_for(&session, OutputMode::Envelope),
        "wrapped"
    );
}

#[test]
fn raw_output_skips_excluded_and_blank_messages() {
    let session = Session::new(Arc::from("/unused"), FrozenContext::builder().build(), None);
    let ids = session.transcript().write().append_batch(vec![
        BaseMessage::ai("archived visible candidate"),
        BaseMessage::ai("  "),
        BaseMessage::ai("latest visible"),
    ]);
    session.transcript().write().set_excluded(ids[0], true);
    assert_eq!(
        extract_output_for(&session, OutputMode::Raw),
        "latest visible"
    );
}

#[test]
fn raw_output_preserves_surrounding_whitespace() {
    let session = session_with(vec![
        BaseMessage::ai("  first \r\n"),
        BaseMessage::ai(" \t\n"),
    ]);
    assert_eq!(
        extract_output_for(&session, OutputMode::Raw),
        "  first \r\n"
    );
}

#[test]
fn raw_and_envelope_share_the_ancestor_boundary() {
    let session = Session::new(Arc::from("/unused"), FrozenContext::builder().build(), None);
    {
        let transcript = session.transcript();
        let mut transcript = transcript.write();
        *transcript = std::mem::take(&mut *transcript).with_ancestor(vec![BaseMessage::ai(
            "<workflow-result>inherited</workflow-result>",
        )]);
    }
    assert_eq!(extract_output_for(&session, OutputMode::Raw), "");
    assert_eq!(extract_output_for(&session, OutputMode::Envelope), "");
    session
        .transcript()
        .write()
        .append(BaseMessage::ai("own plain output"));
    assert_eq!(
        extract_output_for(&session, OutputMode::Raw),
        "own plain output"
    );
    assert_eq!(
        extract_output_for(&session, OutputMode::Envelope),
        "own plain output"
    );
}

#[test]
fn board_worker_empty_review_cannot_reuse_a_pass_from_an_older_attempt() {
    let session = session_with(vec![
        BaseMessage::human("first review"),
        BaseMessage::ai("PASS old evidence"),
        BaseMessage::human("review changes"),
        BaseMessage::ai("  "),
    ]);
    assert_eq!(extract_output_for(&session, OutputMode::Raw), "");
}
