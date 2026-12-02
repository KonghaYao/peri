use std::collections::BTreeMap;

use serde_json::json;

use super::{
    AutomationAgentConfig, AutomationCreatedBy, AutomationEnvironment, AutomationEnvironmentView,
    AutomationInputContent, AutomationInputMessage, AutomationPatch, AutomationRow,
    AutomationSchedule, AutomationStatus, AutomationTarget, AutomationWindow, ContainerSize,
    InvocationError, InvocationRow, InvocationSource, InvocationStatus, PauseReason, SkipReason,
};
use crate::domain::agents::AgentDefinition;

fn target(agent_id: Option<&str>) -> AutomationTarget {
    AutomationTarget::NewSession {
        agent: agent_id.is_none().then(|| {
            AutomationAgentConfig::from(&AgentDefinition {
                model: "gpt-5".into(),
                name: Some("ignored".into()),
                metadata: BTreeMap::from([("ignored".into(), "x".into())]),
                ..AgentDefinition::new("gpt-5")
            })
        }),
        agent_id: agent_id.map(str::to_owned),
        environment: AutomationEnvironment::None,
        input: vec![AutomationInputMessage {
            content: vec![AutomationInputContent::InputText {
                text: "summarize the repo".into(),
            }],
            ..message()
        }],
        metadata: BTreeMap::new(),
        vault_ids: Vec::new(),
        session_id: None,
    }
}

fn message() -> AutomationInputMessage {
    AutomationInputMessage {
        content: Vec::new(),
        role: super::InputRole::User,
        kind: super::InputMessageKind::Message,
    }
}

fn periodic(target: AutomationTarget) -> AutomationRow {
    AutomationRow {
        id: "auto_1".into(),
        created_at: 100,
        name: "nightly".into(),
        status: AutomationStatus::Active,
        pause_reason: None,
        created_by: AutomationCreatedBy::Developer,
        metadata: BTreeMap::from([("team".into(), "a".into())]),
        schedule: AutomationSchedule::Periodic {
            expression: "0 3 * * *".into(),
            timezone: "Asia/Tokyo".into(),
        },
        next_run_at: Some(200),
        target,
    }
}

fn once(target: AutomationTarget) -> AutomationRow {
    AutomationRow {
        id: "auto_2".into(),
        created_at: 100,
        name: "once".into(),
        status: AutomationStatus::Active,
        pause_reason: None,
        created_by: AutomationCreatedBy::Developer,
        metadata: BTreeMap::new(),
        schedule: AutomationSchedule::Once { run_at: 300 },
        next_run_at: Some(300),
        target,
    }
}

#[test]
fn the_periodic_projection_has_the_official_fields() {
    let value = serde_json::to_value(periodic(target(Some("agent_1"))).object()).expect("json");
    assert_eq!(value["object"], "agent.automation");
    assert_eq!(value["type"], "periodic");
    assert_eq!(value["expression"], "0 3 * * *");
    assert_eq!(value["timezone"], "Asia/Tokyo");
    assert_eq!(value["status"], "active");
    assert!(value.get("run_at").is_none());
    assert!(value["pause_reason"].is_null());
    assert_eq!(value["created_by"]["type"], "developer");
    assert_eq!(value["target"]["type"], "new_session");
    assert_eq!(value["target"]["agent_id"], "agent_1");
    assert!(value["target"]["agent"].is_null());
    assert_eq!(value["target"]["environment"]["type"], "none");
    assert_eq!(value["target"]["input"][0]["type"], "message");
    assert_eq!(value["target"]["input"][0]["role"], "user");
    assert_eq!(
        value["target"]["input"][0]["content"][0]["type"],
        "input_text"
    );
    assert!(value.get("next_run_at").is_none());
}

#[test]
fn the_once_projection_has_run_at_without_a_cron() {
    let value = serde_json::to_value(once(target(None)).object()).expect("json");
    assert_eq!(value["type"], "once");
    assert_eq!(value["run_at"], 300);
    assert!(value.get("expression").is_none());
    assert!(value.get("timezone").is_none());
    assert_eq!(value["target"]["agent"]["model"], "gpt-5");
}

#[test]
fn the_inline_agent_drops_agent_identity_but_keeps_every_config_field() {
    let value = serde_json::to_value(periodic(target(None)).object()).expect("json");
    let agent = &value["target"]["agent"];
    assert!(agent.get("name").is_none());
    assert!(agent.get("metadata").is_none());
    assert_eq!(
        agent["multi_agent"]["max_concurrent_subagents"],
        serde_json::Value::Null
    );
    assert_eq!(agent["reasoning"]["effort"], serde_json::Value::Null);
    assert_eq!(agent["service_tier"], "auto");
    assert_eq!(agent["text"]["verbosity"], "medium");
    assert_eq!(agent["compaction"]["async"], false);
    assert_eq!(agent["experimental"]["time_awareness"], false);
    assert_eq!(agent["tools"], json!([]));
}

#[test]
fn the_persisted_target_keeps_null_identity_keys_for_the_column_checks() {
    let value = serde_json::to_value(target(None)).expect("target json");
    assert_eq!(value["agent_id"], serde_json::Value::Null);
    assert_eq!(value["session_id"], serde_json::Value::Null);
    let existing = AutomationTarget::ExistingSession {
        instructions: "check the queue".into(),
        session_id: "sess_1".into(),
        agent_id: None,
    };
    let value = serde_json::to_value(&existing).expect("target json");
    assert_eq!(value["type"], "existing_session");
    assert_eq!(value["session_id"], "sess_1");
    assert_eq!(value["agent_id"], serde_json::Value::Null);
    assert_eq!(existing.agent_id(), None);
    assert_eq!(existing.session_id(), Some("sess_1"));
}

#[test]
fn a_hosted_target_projects_every_override_as_null() {
    let environment = AutomationEnvironmentView::from(&AutomationEnvironment::OpenAiHosted {
        environment_id: Some("env_1".into()),
    });
    let value = serde_json::to_value(environment).expect("environment json");
    assert_eq!(value["type"], "openai_hosted");
    assert_eq!(value["environment_id"], "env_1");
    for field in [
        "capability_directories",
        "container_size",
        "desktop",
        "environment_template_id",
        "files",
        "network",
        "packages",
        "plugins",
        "skills",
    ] {
        assert!(value[field].is_null(), "{field} must be an explicit null");
    }
    assert_eq!(
        serde_json::to_value(ContainerSize::Large).expect("container size"),
        "large"
    );
}

#[test]
fn messages_join_as_paragraphs() {
    let messages = vec![
        AutomationInputMessage {
            content: vec![AutomationInputContent::InputText {
                text: "first".into(),
            }],
            ..message()
        },
        AutomationInputMessage {
            content: vec![
                AutomationInputContent::InputText {
                    text: "second".into(),
                },
                AutomationInputContent::InputText {
                    text: " line".into(),
                },
            ],
            ..message()
        },
    ];
    assert_eq!(
        AutomationInputMessage::join_texts(&messages),
        "first\n\nsecond line"
    );
}

#[test]
fn an_image_input_is_rejected_not_dropped() {
    let error = serde_json::from_value::<AutomationInputMessage>(json!({
        "role": "user",
        "content": [{"type": "input_image", "image_url": "https://example.test/a.png"}]
    }))
    .expect_err("images are not deliverable");
    assert!(error.to_string().contains("input_image"), "{error}");
}

#[test]
fn the_invocation_projection_has_the_official_fields_and_hides_the_lease() {
    let row = InvocationRow {
        automation_id: "auto_1".into(),
        id: "inv_1".into(),
        created_at: 400,
        scheduled_at: Some(200),
        status: InvocationStatus::Failed,
        source: InvocationSource::scheduled(&periodic(target(Some("agent_1")))),
        session_id: Some("sess_1".into()),
        error: Some(InvocationError::new("target_session_failed", "gone")),
        skip_reason: None,
        claimed_by: Some("worker-a".into()),
        lease_expires_at: Some(500),
        attempts: 2,
        finished_at: Some(410),
    };
    let value = serde_json::to_value(row.object()).expect("invocation json");
    assert_eq!(value["object"], "agent.automation.invocation");
    assert_eq!(value["scheduled_at"], 200);
    assert_eq!(value["status"], "failed");
    assert_eq!(value["error"]["code"], "target_session_failed");
    assert!(value["skip_reason"].is_null());
    assert_eq!(value["source"]["type"], "automation");
    assert_eq!(value["source"]["automation"]["id"], "auto_1");
    for hidden in ["claimed_by", "lease_expires_at", "attempts", "finished_at"] {
        assert!(value.get(hidden).is_none(), "{hidden} is internal");
    }

    let manual = InvocationRow {
        scheduled_at: None,
        status: InvocationStatus::Queued,
        source: InvocationSource::Manual,
        error: None,
        skip_reason: None,
        session_id: None,
        ..row
    };
    let value = serde_json::to_value(manual.object()).expect("invocation json");
    assert!(value["scheduled_at"].is_null());
    assert_eq!(value["source"]["type"], "manual");
}

#[test]
fn a_skipped_invocation_carries_the_pending_delivery_reason() {
    let row = InvocationRow {
        automation_id: "auto_1".into(),
        id: "inv_2".into(),
        created_at: 1,
        scheduled_at: Some(1),
        status: InvocationStatus::Skipped,
        source: InvocationSource::Manual,
        session_id: Some("sess_1".into()),
        error: None,
        skip_reason: Some(SkipReason::PendingDelivery),
        claimed_by: None,
        lease_expires_at: None,
        attempts: 1,
        finished_at: Some(2),
    };
    let value = serde_json::to_value(row.object()).expect("invocation json");
    assert_eq!(value["skip_reason"], "pending_delivery");
    assert!(value["error"].is_null());
}

#[test]
fn the_update_patch_replaces_the_whole_target_and_advances_the_schedule() {
    let mut row = periodic(target(Some("agent_1")));
    let patch = AutomationPatch {
        name: Some("renamed".into()),
        metadata: Some(BTreeMap::from([("team".into(), "b".into())])),
        target: Some(target(None)),
        schedule: Some(AutomationSchedule::Periodic {
            expression: "*/5 * * * *".into(),
            timezone: "UTC".into(),
        }),
        next_run_at: Some(250),
        expected: None,
    };
    patch.apply_to(&mut row);
    assert_eq!(row.name, "renamed");
    assert_eq!(row.metadata["team"], "b");
    assert!(matches!(
        row.target,
        AutomationTarget::NewSession { agent: Some(_), .. }
    ));
    assert_eq!(row.schedule.expression(), Some("*/5 * * * *"));
    assert_eq!(row.next_run_at, Some(250));
}

#[test]
fn pause_reasons_and_statuses_serialize_with_the_official_spelling() {
    assert_eq!(
        serde_json::to_value(PauseReason::TargetSessionFailed).expect("pause"),
        "target_session_failed"
    );
    assert_eq!(
        serde_json::to_value(AutomationStatus::Completed).expect("status"),
        "completed"
    );
    assert_eq!(
        serde_json::to_value(AutomationStatus::Paused).expect("status"),
        "paused"
    );
    assert_eq!(AutomationStatus::Active.as_str(), "active");
    assert_eq!(AutomationWindow::desc(20).fetch_limit(), 21);
    assert_eq!(
        serde_json::to_value(AutomationCreatedBy::Agent {
            session_id: "sess_1".into(),
            tool_call_id: "call_1".into()
        })
        .expect("created by"),
        json!({"type": "agent", "session_id": "sess_1", "tool_call_id": "call_1"})
    );
    assert_eq!(
        AutomationSchedule::Once { run_at: 1 }.kind().as_str(),
        "once"
    );
    assert_eq!(
        AutomationSchedule::Periodic {
            expression: "* * * * *".into(),
            timezone: "UTC".into()
        }
        .kind()
        .as_str(),
        "periodic"
    );
}
