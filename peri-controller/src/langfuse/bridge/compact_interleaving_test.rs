use super::*;
use langfuse_client::types::ObservationLevel;
use peri_acp_types::compact::CompactOutcome;
use peri_agent::agent::events::CompactStrategy;

#[tokio::test]
async fn compact_outcomes_follow_their_own_stage_when_agents_interleave() {
    let h = harness();
    let child = child_id(41);
    h.tracer.lock().on_turn_start("hello");
    h.main_tool_start("fork", "Agent");
    h.child_start(child, "worker", false);
    h.main_stage_start(Stage::Compact);
    h.child_stage_start(child, Stage::Compact);
    let start = |agent_id| ObserveEvent::CompactStarted {
        attempt_id: h.turn.clone(),
        agent_id,
        step: 1,
        strategy: CompactStrategy::Async,
    };
    let end = |agent_id, outcome| ObserveEvent::CompactEnded {
        attempt_id: h.turn.clone(),
        agent_id,
        step: 1,
        strategy: CompactStrategy::Async,
        outcome,
        deferral: None,
    };
    h.b1.process_observe_event(&start(h.main));
    h.b2.process_observe_event(&start(child));
    h.b1.process_observe_event(&end(h.main, CompactOutcome::Failed));
    h.main_stage_end(Stage::Compact, StageStatus::Error);
    h.b2.process_observe_event(&end(child, CompactOutcome::Deferred));
    h.b2.process_observe_event(&end(child, CompactOutcome::Deferred));
    h.child_stage_end(child, Stage::Compact, StageStatus::Done);
    h.child_stop(child, "finished");
    h.main_tool_end("fork");
    h.turn_end();
    let events = h.session.events_snapshot();
    let graph = build_graph(&events);
    let child_obs = events
        .iter()
        .find_map(|event| match event {
            IngestionEvent::ObservationCreate { body, .. }
                if body.name.as_deref() == Some("subagent-worker") =>
            {
                body.id.as_ref()
            }
            _ => None,
        })
        .unwrap();
    let mut count = 0;
    for event in &events {
        let IngestionEvent::SpanCreate { body, .. } = event else {
            continue;
        };
        if body.name.as_deref() != Some("compact") {
            continue;
        }
        count += 1;
        let stage = body.parent_observation_id.as_ref().unwrap();
        let owner = graph[stage].as_ref().unwrap();
        let output = body.output.as_ref().unwrap();
        if owner == child_obs {
            assert_eq!(output["outcome"], "Deferred");
            assert_ne!(body.level, Some(ObservationLevel::Error));
        } else {
            assert_eq!(owner, &h.tracer.lock().agent_observation_id);
            assert_eq!(output["outcome"], "Failed");
            assert_eq!(body.level, Some(ObservationLevel::Error));
        }
    }
    assert_eq!(count, 2);
}

#[tokio::test]
async fn fast_reason_and_act_keep_parents_of_every_generation_and_tool() {
    let h = harness();
    h.tracer.lock().on_turn_start("hello");
    h.main_stage_start(Stage::Reason);
    h.main_llm_start(0);
    h.main_llm_end(0, "done");
    h.main_stage_end(Stage::Reason, StageStatus::Done);
    h.main_stage_start(Stage::Act);
    h.main_tool_start("read", "Read");
    h.main_tool_end("read");
    h.main_stage_end(Stage::Act, StageStatus::Done);
    h.turn_end();
    let events = h.session.events_snapshot();
    let graph = build_graph(&events);
    for parent in graph.values().flatten() {
        assert!(
            graph.contains_key(parent) || parent == &h.tracer.lock().trace_id,
            "dangling parent {parent}"
        );
    }
    for name in ["stage-act", "stage-reason"] {
        assert!(events
            .iter()
            .any(|e| matches!(e, IngestionEvent::SpanCreate {body, ..}
            if body.name.as_deref() == Some(name))));
    }
}

#[tokio::test]
async fn compact_replay_keeps_partial_success_and_closes_the_original_stage() {
    let h = harness();
    let child = child_id(42);
    h.tracer.lock().on_turn_start("hello");
    h.child_start(child, "worker", false);
    h.child_stage_start(child, Stage::Compact);
    h.b2.process_observe_event(&ObserveEvent::CompactStarted {
        attempt_id: h.turn.clone(),
        agent_id: child,
        step: 3,
        strategy: CompactStrategy::Async,
    });
    h.b2.process_observe_event(&ObserveEvent::CompactEnded {
        attempt_id: h.turn.clone(),
        agent_id: child,
        step: 3,
        strategy: CompactStrategy::Async,
        outcome: CompactOutcome::MicroAppliedThenFullFailed,
        deferral: None,
    });
    h.child_stage_end(child, Stage::Compact, StageStatus::Done);
    h.main_tool_start("fork", "Agent");
    h.child_stop(child, "ok");
    h.main_tool_end("fork");
    h.turn_end();
    let events = h.session.events_snapshot();
    let compact = events
        .iter()
        .find_map(|event| match event {
            IngestionEvent::SpanCreate { body, .. } if body.name.as_deref() == Some("compact") => {
                Some(body)
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(compact.level, Some(ObservationLevel::Warning));
    assert_eq!(
        compact.output.as_ref().unwrap()["outcome"],
        "MicroAppliedThenFullFailed"
    );
    assert!(events.iter().any(|event| matches!(event, IngestionEvent::SpanCreate {body, ..} if body.name.as_deref()==Some("stage-compact") && body.id == compact.parent_observation_id)));
}

#[tokio::test]
async fn skipped_compact_cannot_become_parent_of_the_next_stage() {
    let h = harness();
    h.tracer.lock().on_turn_start("hello");
    h.main_stage_start(Stage::Compact);
    h.main_stage_start(Stage::Reason);
    h.main_stage_end(Stage::Reason, StageStatus::Done);
    h.turn_end();
    let events = h.session.events_snapshot();
    let agent = h.tracer.lock().agent_observation_id.clone();
    assert!(events.iter().any(|event| matches!(event, IngestionEvent::SpanCreate {body, ..}
         if body.name.as_deref() == Some("stage-reason") && body.parent_observation_id.as_ref() == Some(&agent))));
}
