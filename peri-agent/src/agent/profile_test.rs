use std::collections::HashSet;

use tokio_util::sync::CancellationToken;

use super::*;

#[test]
fn default_profile_preserves_workflow_execution_contract() {
    let profile = ExecutionProfile::default();
    assert!(profile.publication.is_none());
    assert_eq!(profile.child.admit, ChildAdmit::None);
    assert_eq!(profile.output, OutputMode::Envelope);
    assert_eq!(
        profile.protocol_tools.terminating,
        TerminatingTools::AllInjected
    );
    assert_eq!(
        profile.protocol_tools.stop_reminder,
        StopReminder::board_submit()
    );
    assert!(profile.cancel.is_none());
    assert!(!profile.cancel_token().is_cancelled());
}

#[test]
fn envelope_wraps_prompt_and_raw_preserves_it() {
    let prompt = "do the task";
    let envelope = OutputMode::Envelope.wrap_prompt(prompt);
    assert!(envelope.starts_with(prompt), "{envelope}");
    assert!(envelope.contains("<workflow-result>"), "{envelope}");
    assert_eq!(OutputMode::Raw.wrap_prompt(prompt), prompt);
}

#[test]
fn terminating_tools_select_from_injected_protocol_tools() {
    let injected = HashSet::from(["BoardSubmit".to_string(), "Other".to_string()]);
    assert_eq!(TerminatingTools::AllInjected.select(&injected), injected);
    assert_eq!(
        TerminatingTools::Named(vec!["BoardSubmit".into(), "Missing".into()]).select(&injected),
        HashSet::from(["BoardSubmit".to_string()])
    );
    assert!(TerminatingTools::Named(vec!["Missing".into()])
        .select(&injected)
        .is_empty());
}

#[test]
fn board_protocol_profile_terminates_only_board_submit() {
    let tools = ProtocolTools::board_submit();
    assert_eq!(
        tools.terminating,
        TerminatingTools::Named(vec!["BoardSubmit".into()])
    );
    assert_eq!(tools.stop_reminder, StopReminder::board_submit());
    let reminder = &tools.stop_reminder;
    assert_eq!(reminder.category, ReminderCategory::Lifecycle);
    assert_eq!(reminder.source, "board");
    assert_eq!(reminder.kind, "board_submit_stop");
    assert_eq!(reminder.severity, ReminderSeverity::Info);
    assert_eq!(reminder.delivery, ReminderDelivery::Configurable);
    assert_eq!(reminder.body, "Board result submitted; ending this run.");
    assert_eq!(reminder.summary.as_deref(), Some("Board result submitted"));
    assert_eq!(reminder.metadata, serde_json::json!({"continue": false}));
}

#[test]
fn injected_cancel_token_is_shared_by_the_profile() {
    let cancel = CancellationToken::new();
    let profile = ExecutionProfile {
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    cancel.cancel();
    assert!(profile.cancel_token().is_cancelled());
}
