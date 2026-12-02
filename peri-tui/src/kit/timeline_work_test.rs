//! Identical long-transcript stimulus for the message area and the SubAgent panel.
//! Set PERI_RENDER_TIMING=1 and run long_timeline_surface_work with --nocapture
//! for the measured slot visits, materializations, retained bytes and frame duration.
use super::atoms::{TranscriptPublication, ViewModelsSnapshot};
use super::tui_render_unit::{TuiAssistantBubble, TuiRenderUnit};
use std::time::Instant;

pub(super) const VIEWPORT: usize = 12;

pub(super) struct Work {
    pub(super) scanned: usize,
    pub(super) updated: usize,
    pub(super) retained: usize,
    pub(super) height: usize,
}

pub(super) struct Sample {
    phase: &'static str,
    work: Work,
}

pub(super) fn message(slot: usize, text: &str) -> TuiRenderUnit {
    let mut bubble = TuiAssistantBubble {
        text: format!("Message {slot} {text}"),
        message_id: Some(format!("row-{slot}")),
        reasoning: None,
        started_at: None,
        duration_ms: None,
        content_hash: 0,
    };
    bubble.recompute_hash();
    TuiRenderUnit::TuiAssistantBubble(bubble.into())
}

pub(super) fn timing_enabled() -> bool {
    std::env::var("PERI_RENDER_TIMING")
        .is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

pub(super) fn exercise(
    surface: &str,
    count: usize,
    mut prepare: impl FnMut(&ViewModelsSnapshot, &TranscriptPublication, u16, usize) -> Work,
) -> Vec<Sample> {
    let mut snap = ViewModelsSnapshot {
        generation: 1,
        items: (0..count)
            .map(|slot| message(slot, "中文🙂 streaming"))
            .collect(),
    };
    let mut publication = TranscriptPublication::default();
    let mut top = 0;
    let mut samples = Vec::new();
    for (phase, width) in [
        ("initial", 100),
        ("follow", 100),
        ("idle", 100),
        ("append", 100),
        ("replace-tail", 100),
        ("resize", 48),
        ("resized-idle", 48),
    ] {
        if matches!(phase, "append" | "replace-tail") {
            let adjacent = snap.generation;
            let tail = message(count, phase);
            if phase == "append" {
                snap.items.push_back(tail);
            } else {
                snap.items.set(count, tail);
            }
            snap.generation += 1;
            publication = TranscriptPublication {
                generation: snap.generation,
                previous_generation: adjacent,
                changed_from: count,
                ..Default::default()
            };
        }
        let start = Instant::now();
        let work = prepare(&snap, &publication, width, top);
        let elapsed_us = start.elapsed().as_micros();
        if timing_enabled() {
            eprintln!(
                "timeline-work surface={surface} count={count} phase={phase} scanned={} updated={} retained_bytes={} elapsed_us={elapsed_us}",
                work.scanned, work.updated, work.retained
            );
        }
        top = work.height.saturating_sub(VIEWPORT);
        samples.push(Sample { phase, work });
    }
    samples
}

pub(super) fn assert_bounded(samples: &[Sample], budget: usize) {
    for Sample { phase, work } in samples {
        assert!(
            work.retained <= budget,
            "{phase} retained {} bytes",
            work.retained
        );
        assert!(work.height > VIEWPORT);
        match *phase {
            "append" | "replace-tail" => {
                assert_eq!(work.scanned, 1, "{phase} scanned slots");
                assert_eq!(work.updated, 1, "{phase} materializations");
            }
            "idle" | "resized-idle" => {
                assert_eq!(work.scanned, 0, "{phase} scanned slots");
                assert_eq!(work.updated, 0, "{phase} materializations");
            }
            _ => {}
        }
    }
}
