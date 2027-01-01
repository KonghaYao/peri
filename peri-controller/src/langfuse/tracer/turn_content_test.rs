use super::TurnContent;
use crate::langfuse::bridge::LangfuseBridge;
use crate::langfuse::config::LangfuseConfig;
use crate::langfuse::fake_session::FakeLangfuseSession;
use crate::langfuse::tracer::LangfuseTracer;
use langfuse_client::IngestionEvent;
use peri_acp_types::event_v2::RenderEvent;
use peri_acp_types::identity::{AgentId, AttemptId};
use peri_acp_types::messages::{BaseMessage, ContentBlock, ImageSource, MessageContent, MessageId};
use peri_acp_types::session::AttemptTelemetryOutcome;
use peri_agent::agent::LangfuseBridgeLike;
use std::sync::Arc;

#[derive(Default)]
struct Source {
    agent: AgentId,
    attempt: AttemptId,
}

impl Source {
    fn delivery(
        &self,
        generation: &str,
        id: &str,
        content: impl Into<MessageContent>,
    ) -> RenderEvent {
        RenderEvent::UserInputDelivered {
            attempt_id: self.attempt.clone(),
            agent_id: self.agent,
            generation: generation.into(),
            input_id: id.into(),
            content: content.into(),
        }
    }

    fn chunk(&self, message_id: MessageId) -> RenderEvent {
        RenderEvent::TextChunk {
            attempt_id: self.attempt.clone(),
            agent_id: self.agent,
            message_id,
            chunk: "partial stream".into(),
        }
    }

    fn commit(&self, steps: usize, messages: Vec<BaseMessage>) -> RenderEvent {
        RenderEvent::StepCommitted {
            attempt_id: self.attempt.clone(),
            agent_id: self.agent,
            steps,
            elapsed_secs: 0.1,
            finalized_messages: Arc::new(messages),
        }
    }
}

fn reasoning() -> ContentBlock {
    ContentBlock::Reasoning {
        text: "hidden reasoning".into(),
        signature: Some("private signature".into()),
    }
}

#[tokio::test]
async fn main_render_fifo_supplies_both_turn_parents_without_leaking_hidden_or_foreign_text() {
    let main = Source::default();
    let session = FakeLangfuseSession::new("turn-content");
    let tracer = Arc::new(parking_lot::Mutex::new(
        LangfuseTracer::new_with_attempt_id(
            session.clone(),
            "turn-content".into(),
            main.attempt.clone(),
            LangfuseConfig::default(),
        ),
    ));
    let bridge = LangfuseBridge::new(tracer.clone(), "model".into(), Some(main.agent.to_string()));
    tracer.lock().on_turn_start("fallback");
    let first = main.delivery("g1", "input", vec![ContentBlock::text("one"), reasoning()]);
    bridge.process_render_event(&first);
    bridge.process_render_event(&first);
    bridge.process_render_event(&main.delivery(
        "g2",
        "input",
        MessageContent::raw(vec![
            serde_json::json!({"type":"text","text":"two"}),
            serde_json::json!({"type":"reasoning","text":"private"}),
        ]),
    ));
    bridge.process_render_event(&main.delivery("g2", "other", "three"));
    let answer = BaseMessage::ai_from_blocks(vec![
        reasoning(),
        ContentBlock::text("real "),
        ContentBlock::ProviderState {
            provider: "p".into(),
            data: serde_json::json!({"text":"private state"}),
        },
        ContentBlock::text("answer"),
    ]);
    bridge.process_render_event(&main.chunk(answer.id()));
    bridge.process_render_event(&main.commit(1, vec![BaseMessage::ai("old"), answer]));
    // 补送已交付输入、其他 agent/attempt 的提交和没有主身份的子任务桥都不得清空本轮答案。
    bridge.process_render_event(&first);
    for other in [
        Source {
            agent: main.agent,
            ..Default::default()
        },
        Source {
            attempt: main.attempt.clone(),
            ..Default::default()
        },
    ] {
        bridge.process_render_event(&other.delivery("other", "foreign", "foreign input"));
        let answer = BaseMessage::ai("foreign output");
        bridge.process_render_event(&other.chunk(answer.id()));
        bridge.process_render_event(&other.commit(2, vec![answer]));
    }
    let child = LangfuseBridge::new(tracer.clone(), "model".into(), None);
    child.process_render_event(&main.delivery("g1", "child", "foreign bridge"));
    let flush = tracer
        .lock()
        .on_turn_end(AttemptTelemetryOutcome::Completed);
    flush.await.unwrap();
    let events = session.events_snapshot();
    let parents: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            IngestionEvent::TraceCreate { body, .. } => Some((&body.input, &body.output)),
            IngestionEvent::ObservationCreate { body, .. }
                if body.name.as_deref() == Some("agent-run") =>
            {
                Some((&body.input, &body.output))
            }
            _ => None,
        })
        .collect();
    assert_eq!(parents.len(), 2);
    for (input, output) in parents {
        assert_eq!(input.as_ref().unwrap(), "one\ntwo\nthree");
        assert_eq!(output.as_ref().unwrap(), "real answer");
    }
}

#[test]
fn fallback_is_replaced_even_by_nontext_delivery_and_finish_releases_the_turn() {
    let source = Source::default();
    let mut turn = TurnContent::default();
    turn.observe(&source.delivery("g", "1", "before start"));
    assert_eq!(turn.finish(), (None, None));
    turn.start("fallback", 1024);
    assert_eq!(turn.finish(), (Some("fallback".to_owned()), None));

    turn.start("fallback", 1024);
    turn.observe(&source.delivery(
        "g",
        "1",
        vec![ContentBlock::Image {
            source: ImageSource::Base64 {
                media_type: "image/png".into(),
                data: "x".repeat(8192),
            },
        }],
    ));
    assert_eq!(turn.finish(), (None, None));
    turn.observe(&source.delivery("g", "2", "late input"));
    assert_eq!(turn.finish(), (None, None));
}

#[test]
fn dropped_chunks_require_a_matching_delivered_message_in_the_snapshot() {
    let source = Source::default();
    let mut turn = TurnContent::default();
    let human = BaseMessage::human("question");
    for delivered in [None, Some(MessageId::new()), Some(human.id())] {
        turn.start("fallback", 1024);
        if let Some(id) = delivered {
            turn.observe(&source.delivery("g", &id.as_uuid().to_string(), "question"));
        }
        turn.observe(&source.commit(1, vec![human.clone(), BaseMessage::ai("committed")]));
        assert_eq!(
            turn.finish().1.as_deref(),
            (delivered == Some(human.id())).then_some("committed")
        );
    }
}

#[test]
fn incomplete_step_tool_and_nontext_messages_never_fall_back_to_older_answers() {
    let source = Source::default();
    for tail in [
        BaseMessage::human("new instruction"),
        BaseMessage::tool_result("call", "private result"),
        BaseMessage::ai_from_blocks(vec![reasoning()]),
        BaseMessage::ai_from_blocks(vec![
            ContentBlock::text("preface"),
            ContentBlock::ToolUse {
                id: "call".into(),
                name: "read".into(),
                input: serde_json::json!({}),
            },
        ]),
        BaseMessage::ai(MessageContent::raw(vec![
            serde_json::json!({"type":"tool_use","name":"read"}),
            serde_json::json!({"type":"text","text":"preface"}),
        ])),
        BaseMessage::ai("   "),
    ] {
        let mut turn = TurnContent::default();
        turn.start("question", 1024);
        let interim = BaseMessage::ai("interim");
        turn.observe(&source.chunk(interim.id()));
        turn.observe(&source.commit(1, vec![interim.clone()]));
        turn.observe(&source.chunk(tail.id()));
        turn.observe(&source.commit(2, vec![interim, tail]));
        assert_eq!(turn.finish().1, None);
    }
}

#[test]
fn only_the_latest_committed_message_can_supply_text() {
    let source = Source::default();
    let mut turn = TurnContent::default();
    let first = BaseMessage::ai("first");
    let second = BaseMessage::ai("second");
    turn.start("question", 1024);
    turn.observe(&source.chunk(first.id()));
    turn.observe(&source.commit(1, vec![first.clone()]));
    turn.observe(&source.chunk(second.id()));
    turn.observe(&source.commit(2, vec![first.clone(), second.clone()]));
    turn.observe(&source.commit(1, vec![first.clone()]));
    assert_eq!(turn.finish().1.as_deref(), Some("second"));

    for event in [
        source.delivery("g", "2", "follow-up"),
        source.chunk(second.id()),
        RenderEvent::ThinkingChunk {
            attempt_id: source.attempt.clone(),
            agent_id: source.agent,
            message_id: second.id(),
            chunk: "private".into(),
        },
        source.commit(2, vec![first.clone()]),
    ] {
        turn.start("question", 1024);
        turn.observe(&source.chunk(first.id()));
        turn.observe(&source.commit(1, vec![first.clone()]));
        turn.observe(&event);
        assert_eq!(turn.finish().1, None);
    }
    turn.start("question", 1024);
    turn.observe(&source.chunk(second.id()));
    turn.observe(&source.commit(1, vec![first]));
    assert_eq!(turn.finish().1, None);
}

#[test]
fn utf8_byte_limits_omit_whole_fields_and_bound_the_delivery_index() {
    let source = Source::default();
    let mut turn = TurnContent::default();
    let exact = "文".repeat(100);
    let oversized = format!("{exact}!");
    turn.start(&oversized, 300);
    assert_eq!(turn.finish().0, None);
    turn.start("", 300);
    turn.observe(&source.delivery("g", "1", exact.clone()));
    let ai = BaseMessage::ai(oversized);
    turn.observe(&source.chunk(ai.id()));
    turn.observe(&source.commit(1, vec![ai]));
    assert_eq!(turn.finish(), (Some(exact.clone()), None));

    turn.start("fallback", 300);
    turn.observe(&source.delivery("g", "1", exact.clone()));
    turn.observe(&source.delivery("g", "2", "next"));
    turn.observe(&source.delivery("g", "3", "suffix"));
    let ai = BaseMessage::ai(exact.clone());
    turn.observe(&source.chunk(ai.id()));
    turn.observe(&source.commit(1, vec![ai]));
    assert_eq!(turn.finish(), (None, Some(exact)));

    turn.start("fallback", 300);
    for i in 0..100 {
        turn.observe(&source.delivery("g", &i.to_string(), "x"));
    }
    assert!(turn.keys_exhausted);
    assert_eq!(turn.finish(), (None, None));
    turn.start("fallback", 300);
    turn.observe(&source.delivery("g", &"x".repeat(4096), "short"));
    assert!(turn.delivered.is_empty());
    assert_eq!(turn.finish().0, None);
}
