//! 2×2 controlled experiment at the Full model boundary. Synthetic inputs, no
//! network or shell execution. Run with --nocapture for one JSON record per arm.
use super::{
    exposed_facts, CompactConfig, CompactStrategy, ContextPressure, MessageTranscript, TestSession,
};
use crate::agent::compact_v2::{
    full::full_compact_inner, run_compact_with_facts, ProviderCapabilities,
};
use crate::agent::token::estimate_request_tokens;
use crate::context_archive_reader::ContextArchiveReader;
use crate::messages::{BaseMessage, ToolCallRequest};
use crate::session::async_result_mailbox::ProtectedResults;
use crate::session::async_router::background_result_reminder;
use peri_acp_types::context_archive::{ArchiveReadRequest, ContextArchiveReadPort};
use peri_acp_types::event::BackgroundTaskResult;
use peri_acp_types::tasks::BgTaskKind;
use peri_model::{
    Model, ModelCapabilities, ModelMessage, ModelRequest, ModelResponse, ModelResult, ModelStream,
    ModelStreamEvent, StopReason,
};
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

const ONLY: &str = "verify-792-41a";
const SHARED: &str = "verify-792-52b";
const PREVIOUS: &str = "policy-587-63c";
const USER: &str = "watch-587-74d";
const REPORT: &str = "report-792-85e";

// The first call seeds a genuine previous Full summary. The second deliberately
// returns no IDs. This tests availability of evidence, not model recall.
#[derive(Default)]
struct Probe(Mutex<Vec<ModelRequest>>);

#[async_trait::async_trait]
impl Model for Probe {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities {
            supports_streaming: true,
            ..Default::default()
        }
    }

    async fn stream(
        &self,
        request: ModelRequest,
        cancellation: CancellationToken,
    ) -> ModelResult<ModelStream> {
        let mut requests = self.0.lock().expect("probe requests should be accessible");
        requests.push(request);
        let summary = if requests.len() == 1 {
            format!("<summary>Continue monitoring under policy {PREVIOUS}.</summary>")
        } else {
            "<summary>Monitoring continues. Verify the remaining output before closing.</summary>"
                .into()
        };
        let response = ModelResponse::try_new(
            ModelMessage::assistant_text(summary),
            StopReason::EndTurn,
            None,
            None,
        )?;
        Ok(ModelStream::with_parent_cancellation(
            futures::stream::iter(vec![Ok(ModelStreamEvent::Completed(response))]),
            cancellation,
        ))
    }
}

// Read through the same reference that reached Full, using a fresh read-only
// resources handle after Full has superseded the original result.
async fn read_back(session: &TestSession, reference: String, canonical: &str) -> usize {
    let reader = ContextArchiveReader::new(
        session.read_only_resources().await,
        session.thread_id.clone(),
    );
    let mut cursor = None;
    let mut recovered = String::new();
    for page_number in 1..=64 {
        let page = reader
            .read(ArchiveReadRequest {
                archive_ref: reference.clone(),
                cursor,
                budget_tokens: Some(2048),
            })
            .await
            .expect("the preview reference should still resolve after Full");
        for entry in page.entries {
            assert_eq!(entry.offset, recovered.len() as u64);
            assert_eq!(entry.encoding, "utf8", "the tool fixture is ASCII");
            recovered.push_str(&entry.data);
        }
        if page.complete {
            assert!(
                recovered == canonical,
                "archive must return the complete original payload"
            );
            assert!(recovered.contains(ONLY));
            return page_number;
        }
        cursor = page.next_cursor;
    }
    panic!("archive pagination did not terminate")
}

fn delivery(output: String) -> BackgroundTaskResult {
    BackgroundTaskResult {
        task_id: "bg-delivery-61".into(),
        agent_name: "Reviewer".into(),
        prompt_summary: "Validate the handoff".into(),
        success: true,
        output,
        tool_calls_count: 3,
        duration_ms: 1500,
        child_thread_id: Some("child-verified-31".into()),
        timed_out: false,
        subagent_failure: None,
        shell_output: None,
    }
}

// Isolate the earlier notification boundary. One extra byte beyond the complete
// body limit must be distinguishable from a loss during Micro or Full.
#[test]
fn agent_delivery_byte_boundary() {
    use peri_acp_types::system_reminder::MAX_REMINDER_BODY_BYTES;
    let mut result = delivery(format!("Completed {REPORT}."));
    let room = MAX_REMINDER_BODY_BYTES - result.to_notification().len();
    result.output.push_str(&"x".repeat(room));
    for (extra, expected_kind) in [(0, "completed"), (1, "notification_failed")] {
        let reminder = background_result_reminder(&result, BgTaskKind::Agent).into_inner();
        assert_eq!(
            result.to_notification().len(),
            MAX_REMINDER_BODY_BYTES + extra
        );
        assert_eq!(reminder.kind, expected_kind);
        assert!(reminder.body.contains(&result.task_id));
        assert_eq!(reminder.body.contains(REPORT), extra == 0);
        println!(
            "PERI_DELIVERY {}",
            serde_json::json!({
                "input_body_bytes": result.to_notification().len(), "kind": reminder.kind,
                "delivered_body_bytes": reminder.body.len(), "id_visible": reminder.body.contains(REPORT),
                "task_visible": reminder.body.contains(&result.task_id),
                "child_visible": reminder.body.contains("child-verified-31")
            })
        );
        result.output.push('x');
    }
}

async fn measure(arm: &str, micro: bool, long: bool) -> usize {
    let session = TestSession::open().await;
    let mut t =
        MessageTranscript::new().with_persistence(session.resources(), session.thread_id.clone());
    let config = CompactConfig::default();
    let probe = Probe::default();
    t.append(BaseMessage::human(format!("Follow policy {PREVIOUS}.")));
    let seed = full_compact_inner(&mut t, Some(&probe), &config, ".")
        .await
        .expect("seed Full should commit");
    assert!(seed
        .summary
        .as_deref()
        .is_some_and(|s| s.contains(PREVIOUS)));
    t.append(BaseMessage::human(format!(
        "Keep watching {USER} until both verifiers finish."
    )));

    let bash = peri_acp_types::builtin_mcp::v5::capability("workspace")
        .expect("workspace capability must exist")
        .tools
        .iter()
        .find(|tool| tool.original_name == "Bash")
        .expect("Bash must be registered");
    // Four 25.6k-character completed results put both histories above 75% of
    // the same 32k window. The latest result alone exceeds the soft recent budget.
    let padding = "progress=running\n".repeat(750);
    let mut checked = None;
    for i in 0..4 {
        let call = format!("read-status-{i}");
        t.append(BaseMessage::ai_with_tool_calls(
            "Check status",
            vec![ToolCallRequest::new(
                &call,
                bash.model_name,
                serde_json::json!({"command": format!("cat status-{i}.log")}),
            )],
        ));
        let body = if i == 3 {
            format!("HEAD_WITNESS\n{padding}{ONLY} {SHARED}\n{padding}TAIL_WITNESS")
        } else {
            padding.repeat(2)
        };
        let id = t.append(BaseMessage::tool_result(call, body));
        if i == 3 {
            checked = Some(id);
        }
    }
    let id = checked.expect("the last tool result must be present");
    let canonical = peri_acp_types::store::serialize_persisted_payload(
        &t.get(id)
            .expect("canonical tool result")
            .clone()
            .into_payload(),
    )
    .expect("tool payload should serialize");

    // Only redundant progress lines change. This is an already covered agent
    // delivery, so it is in history, not the protected unread mailbox.
    let extra = "Checked worker state. No change.\n".repeat(if long { 240 } else { 0 });
    let result = delivery(format!(
        "{extra}Completed {REPORT}. Watch {SHARED}.\n{extra}"
    ));
    t.append_system_reminder(background_result_reminder(&result, BgTaskKind::Agent));
    t.append(BaseMessage::ai(
        "Received the handoff. Monitoring continues.",
    ));
    let estimated_tokens =
        estimate_request_tokens(&t.visible_model_messages().expect("model history"), &[]);
    let pressure = ContextPressure {
        estimated_tokens,
        context_window: 32768,
        output_reserve: 2048,
        predicted_tool_growth: 0,
        safety_buffer: 0,
        cache_hit_rate: 0.0,
    };
    let mut facts = exposed_facts(&t, &session.thread_id);
    facts
        .tool_retention
        .insert(bash.model_name.to_lowercase(), bash.context_retention);
    if micro {
        let mut failures = 0;
        let applied = run_compact_with_facts(
            &mut t,
            None,
            &config,
            false,
            &pressure,
            false,
            &mut failures,
            ".",
            None,
            &ProtectedResults::default(),
            &facts,
            &ProviderCapabilities::default(),
        )
        .await;
        assert_eq!(applied.strategy, CompactStrategy::Micro);
        assert!(
            applied.affected_count > 0,
            "Micro must commit a nonempty plan"
        );
    }
    let reference = t
        .projection_ref(id)
        .and_then(|d| d.archive_catalog.as_ref())
        .map(|catalog| catalog.reference().expect("a valid catalog reference"));
    assert_eq!(reference.is_some(), micro);

    // Force a later Full in every arm. The auto controller never commits both
    // strategies in one decision. Do not infer natural Full frequency here.
    let measured = full_compact_inner(&mut t, Some(&probe), &config, ".")
        .await
        .expect("measured Full should commit");
    assert!(measured.affected_count > 0);
    assert!(
        t.get(id).is_none(),
        "Full releases excluded entries from memory"
    );
    let stored = session
        .resources
        .load_session_snapshot(&session.thread_id)
        .await
        .expect("read committed flags");
    assert!(stored.flags[&id].excluded);
    let source = stored
        .payloads
        .iter()
        .find(|p| p.id() == id)
        .expect("canonical result retained");
    assert!(
        peri_acp_types::store::serialize_persisted_payload(source)
            .expect("reserialize committed tool result")
            == canonical
    );
    let mut requests = probe
        .0
        .into_inner()
        .expect("probe must retain both Full requests");
    assert_eq!(requests.len(), 2);
    let request = requests.pop().expect("measured Full request");
    let wire = serde_json::to_string(&request.messages).expect("serialize Full messages");
    let text: String = request
        .messages
        .iter()
        .filter_map(ModelMessage::text_content)
        .collect();
    let chars = text.chars().count();
    for marker in [
        PREVIOUS,
        USER,
        REPORT,
        "HEAD_WITNESS",
        "TAIL_WITNESS",
        "bg-delivery-61",
    ] {
        assert!(text.contains(marker), "{arm} lost {marker}");
    }
    assert!(
        wire.contains("cat status-3.log"),
        "Bash arguments should remain"
    );
    assert_eq!(wire.matches(ONLY).count(), usize::from(!micro));
    assert_eq!(text.matches(SHARED).count(), if micro { 1 } else { 2 });
    assert_eq!(
        text.matches("Checked worker state.").count(),
        if long { 480 } else { 0 }
    );
    let pages = if let Some(reference) = reference {
        assert!(
            text.contains(&reference),
            "the model needs the actual archive reference"
        );
        Some(read_back(&session, reference, &canonical).await)
    } else {
        None
    };
    println!(
        "PERI_DENSITY {}",
        serde_json::json!({
            "arm": arm, "micro": micro, "long": long, "pre_micro_est_tokens": estimated_tokens,
            "full_text_chars": chars, "full_messages_json_bytes": wire.len(),
            "tool_only_hits": text.matches(ONLY).count(), "shared_hits": text.matches(SHARED).count(),
            "old_summary": text.contains(PREVIOUS), "user": text.contains(USER), "agent": text.contains(REPORT),
            "verified_post_full_archive_pages": pages
        })
    );
    chars
}

#[tokio::test]
async fn micro_full_delivery_density_factorial() {
    let a = measure("A", true, true).await;
    let b = measure("B", false, true).await;
    let c = measure("C", true, false).await;
    let d = measure("D", false, false).await;
    assert!(a < b && c < d && a > c && b > d);
    assert_eq!(
        a - c,
        b - d,
        "delivery length delta survives either Micro setting"
    );
}
