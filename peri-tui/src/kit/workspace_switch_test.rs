use super::*;
use crate::acp_client::client::execution_targets::Proposal;
use serial_test::serial;

fn page(epoch: u64, target: &str) -> Targets {
    let local = Target {
        target_id: "local".into(),
        transport: "local".into(),
        host: None,
        root: "/base".into(),
        start_dir: "ui".into(),
    };
    let ssh = Target {
        target_id: "build".into(),
        transport: "ssh".into(),
        host: Some("builder".into()),
        root: "/srv/project".into(),
        start_dir: "api".into(),
    };
    Targets {
        workspace_epoch: epoch,
        active_target: target.into(),
        enabled: true,
        cwd: if target == "local" {
            "/base/ui"
        } else {
            "/srv/project/api"
        }
        .into(),
        targets: vec![local, ssh],
        proposal: None,
    }
}

fn begin(id: &Identity, token: Uuid) {
    VIEW.set(ViewState {
        identity: Some(id.clone()),
        page: Some(Arc::new(page(7, "local"))),
        pending: Some(token),
        switching: true,
        ..ViewState::default()
    });
}

#[test]
#[serial]
fn late_or_reloaded_session_reply_cannot_publish() {
    reset();
    let id = ("a".to_string(), 1);
    let token = Uuid::new_v4();
    begin(&id, token);
    publish(&("a".to_string(), 2), token, Ok(page(8, "build")));
    publish(&id, Uuid::new_v4(), Ok(page(8, "build")));
    assert!(input_blocked());
    assert_eq!(
        VIEW.state().read().page.as_ref().unwrap().workspace_epoch,
        7
    );
    reset();
    publish(&id, token, Ok(page(8, "build")));
    assert!(VIEW.state().read().page.is_none());
}

#[test]
#[serial]
fn switch_retires_file_state_only_and_preserves_ownership_and_history() {
    reset();
    let id = ("a".to_string(), 2);
    let token = Uuid::new_v4();
    let old_session = atoms::ACTIVE_SESSION_ID.state().read().clone();
    let old_cwd = atoms::ACTIVE_EXECUTION_CWD.state().read().clone();
    let old_draft = atoms::INPUT_SNAPSHOT.state().read().clone();
    let history = atoms::VIEW_MODELS.state().read().generation;
    let boundary = atoms::BRIDGE_RESET_COUNTER.get();
    atoms::ACTIVE_SESSION_ID.set(id.0.clone());
    atoms::ACTIVE_EXECUTION_CWD.set(Some("/base/ui".into()));
    atoms::INPUT_SNAPSHOT.set(atoms::InputSnapshot {
        text: "plain text".into(),
        cursor_char: 4,
    });
    atoms::PENDING_ATTACHMENTS.set(vec![atoms::PendingAttachment::image("image/png", "AA==")]);
    atoms::FILE_LIST.set(vec!["a.rs".into()]);
    atoms::REWIND_TARGET_TEXT.set(Some("a.rs".into()));
    atoms::AT_MENTION_ACTIVE.set(true);
    begin(&id, token);
    assert!(input_blocked());
    publish(&id, token, Ok(page(8, "build")));
    assert!(!input_blocked());
    assert_eq!(
        VIEW.state().read().status_label().as_deref(),
        Some("SSH · builder · /srv/project/api")
    );
    assert_eq!(with_local_epoch(|epoch| epoch), None);
    assert!(atoms::FILE_LIST.state().read().is_empty());
    assert!(atoms::PENDING_ATTACHMENTS.state().read().is_empty());
    assert!(atoms::REWIND_TARGET_TEXT.state().read().is_none());
    assert!(!atoms::AT_MENTION_ACTIVE.get());
    assert_eq!(atoms::INPUT_SNAPSHOT.state().read().text, "plain text");
    assert_eq!(atoms::ACTIVE_SESSION_ID.state().read().as_str(), "a");
    assert_eq!(
        atoms::ACTIVE_EXECUTION_CWD.state().read().as_deref(),
        Some("/base/ui")
    );
    assert_eq!(atoms::BRIDGE_RESET_COUNTER.get(), boundary);
    assert_eq!(atoms::VIEW_MODELS.state().read().generation, history);
    let reply = Uuid::new_v4();
    VIEW.state().write().pending = Some(reply);
    publish(&id, reply, Ok(page(9, "local")));
    assert_eq!(with_local_epoch(|epoch| epoch), Some(9));
    atoms::ACTIVE_SESSION_ID.set(old_session);
    atoms::ACTIVE_EXECUTION_CWD.set(old_cwd);
    atoms::INPUT_SNAPSHOT.set(old_draft);
    atoms::NOTIFICATION.set(None);
    reset();
}

#[test]
#[serial]
fn refusal_is_not_a_waiting_switch_and_uncertain_reply_requires_read_back() {
    let id = ("a".into(), 3);
    let token = Uuid::new_v4();
    begin(&id, token);
    publish(&id, token, Err(AcpError::new(-32010, "workspace_busy")));
    assert!(!input_blocked());
    assert_eq!(with_local_epoch(|v| v), Some(7));
    assert!(VIEW.state().read().pending.is_none());
    begin(&id, token);
    publish(&id, token, Err(AcpError::new(-32603, "unknown outcome")));
    assert!(input_blocked());
    let read = Uuid::new_v4();
    VIEW.state().write().pending = Some(read);
    publish(&id, read, Ok(page(8, "build")));
    assert!(!input_blocked());
    assert_eq!(with_local_epoch(|v| v), None);
    atoms::NOTIFICATION.set(None);
    reset();
}

#[test]
#[serial]
fn next_turn_invalidates_the_rendered_proposal_and_suspension_is_busy() {
    let id = ("a".into(), 4);
    let mut proposed = page(7, "local");
    proposed.proposal = Some(Proposal {
        target_id: "build".into(),
        request_id: "one".into(),
    });
    let old = Arc::new(proposed);
    VIEW.set(ViewState {
        identity: Some(id.clone()),
        page: Some(old.clone()),
        ..ViewState::default()
    });
    assert!(VIEW.state().read().can_confirm(&id, &old));
    SUSPENDED.set(true);
    assert!(busy());
    turn_started();
    assert!(!VIEW.state().read().can_confirm(&id, &old));
    assert!(
        VIEW.state()
            .read()
            .page
            .as_ref()
            .unwrap()
            .proposal
            .is_none()
    );
    reset();
}

#[test]
#[serial]
fn no_host_configuration_keeps_local_file_completion() {
    reset();
    let id = ("disabled".into(), 5);
    let token = Uuid::new_v4();
    VIEW.set(ViewState {
        identity: Some(id.clone()),
        pending: Some(token),
        ..ViewState::default()
    });
    let mut disabled = page(0, "local");
    disabled.enabled = false;
    disabled.targets.clear();
    let old = atoms::FILE_LIST.state().read().clone();
    atoms::FILE_LIST.set(vec!["a.rs".into()]);
    publish(&id, token, Ok(disabled));
    assert_eq!(with_local_epoch(|e| e), Some(0));
    assert_eq!(atoms::FILE_LIST.state().read().as_slice(), &["a.rs"]);
    atoms::FILE_LIST.set(old);
    reset();
}

#[test]
#[serial]
fn draft_mentions_require_resolution_before_switching_but_emails_do_not() {
    let old = atoms::INPUT_SNAPSHOT.state().read().clone();
    for (text, blocked) in [
        ("email test@example.com", false),
        ("look @src/a.rs#L3", true),
        ("check @\"a b.txt\"", true),
    ] {
        atoms::INPUT_SNAPSHOT.set(atoms::InputSnapshot {
            text: text.into(),
            cursor_char: 0,
        });
        assert_eq!(has_draft_mentions(), blocked);
        assert_eq!(atoms::INPUT_SNAPSHOT.state().read().text, text);
    }
    atoms::INPUT_SNAPSHOT.set(old);
}
