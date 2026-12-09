use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::{broadcast, watch};

use super::*;
use crate::domain::{ItemKind, ItemSource, ItemView, RawFrame};
use crate::service::SubscriptionStream;

fn item(seq: u64) -> StreamEvent {
    StreamEvent::Item(ItemView {
        id: format!("itim_{seq}"),
        seq,
        item_id: format!("itim_{seq}"),
        kind: ItemKind::Message,
        source: ItemSource::root(),
        payload: json!({ "text": format!("item-{seq}") }),
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        truncated: false,
    })
}

fn seqs(frames: &[StreamFrame]) -> Vec<u64> {
    frames
        .iter()
        .filter_map(|frame| match frame {
            StreamFrame::Event(StreamEvent::Item(item)) => Some(item.seq),
            _ => None,
        })
        .collect()
}

struct Harness {
    sender: broadcast::Sender<StreamEvent>,
    tail: Arc<AtomicU64>,
    end: Option<watch::Sender<Option<GapReason>>>,
}

impl Harness {
    fn tail(&self, seq: u64) {
        self.tail
            .fetch_max(seq, std::sync::atomic::Ordering::Relaxed);
    }
}

/// One subscription whose live channel is controlled by the test.
fn active(
    backlog: Vec<StreamEvent>,
    start: u64,
    capacity: usize,
    ending: bool,
    heartbeat: Duration,
) -> (ActiveSubscription, Harness) {
    let (sender, receiver) = broadcast::channel(capacity);
    let tail = Arc::new(AtomicU64::new(0));
    let (live, end) = if ending {
        let (tx, rx) = watch::channel(None);
        (SubscriptionStream::ending(receiver, rx), Some(tx))
    } else {
        (SubscriptionStream::detached(receiver), None)
    };
    let subscription = EventSubscription::starting_at(backlog, live, Arc::clone(&tail), start);
    let active = if heartbeat.is_zero() {
        ActiveSubscription::without_heartbeat(subscription)
    } else {
        ActiveSubscription::new(subscription, heartbeat)
    };
    (active, Harness { sender, tail, end })
}

/// Backlog and live overlap after registration: seq is the only dedupe key, so
/// the reader sees each persisted row once and in order.
#[tokio::test]
async fn backlog_and_live_overlap_dedupe_by_seq() {
    let (mut active, harness) = active(vec![item(2), item(3)], 1, 8, false, Duration::ZERO);
    harness.sender.send(item(3)).expect("live duplicate");
    harness.sender.send(item(4)).expect("live next");

    let mut frames = Vec::new();
    for _ in 0..3 {
        match active.next_frame().await {
            Some(frame @ StreamFrame::Event(_)) => frames.push(frame),
            other => panic!("expected an item, got {other:?}"),
        }
    }
    assert_eq!(seqs(&frames), vec![2, 3, 4], "{frames:?}");
    assert_eq!(active.last_seq(), 4);
}

/// Items at or below the registration cursor are not replayed: an explicit
/// cursor is never widened by what the store or tail reports later.
#[tokio::test]
async fn items_at_or_below_the_start_are_not_delivered() {
    let (mut active, harness) =
        active(vec![item(4), item(5), item(6)], 5, 8, false, Duration::ZERO);
    harness.tail(9);
    assert_eq!(
        active.next_frame().await,
        Some(StreamFrame::Event(item(6))),
        "only the row after the caller's cursor is delivered"
    );
    assert_eq!(active.last_seq(), 6);
}

/// A lagging receiver gets exactly one gap (as an upper bound on persisted
/// rows) and the stream ends: continuing could hide a turn terminal.
#[tokio::test]
async fn a_lagged_reader_gets_one_gap_and_the_stream_ends() {
    let (mut active, harness) = active(Vec::new(), 7, 1, false, Duration::ZERO);
    for seq in 8..=10 {
        harness.sender.send(item(seq)).expect("fill the channel");
    }
    assert_eq!(
        active.next_frame().await,
        Some(StreamFrame::Gap {
            from_seq: 8,
            to_seq: 9,
            reason: GapReason::Lag,
        }),
        "the gap starts after the last delivered seq"
    );
    assert_eq!(active.next_frame().await, None, "a gap is terminal");
}

/// A transport gap from the live channel is terminal and travels verbatim.
#[tokio::test]
async fn a_transport_gap_is_forwarded_then_ends_the_stream() {
    let (mut active, harness) = active(Vec::new(), 3, 8, false, Duration::ZERO);
    harness.sender.send(item(4)).expect("item");
    harness
        .sender
        .send(StreamEvent::Gap {
            from_seq: 5,
            to_seq: 5,
            reason: GapReason::Transport,
        })
        .expect("gap");

    assert_eq!(active.next_frame().await, Some(StreamFrame::Event(item(4))));
    assert_eq!(
        active.next_frame().await,
        Some(StreamFrame::Gap {
            from_seq: 5,
            to_seq: 5,
            reason: GapReason::Transport,
        })
    );
    assert_eq!(active.next_frame().await, None);
}

/// The heartbeat reports the session tail; it is not an item and never moves
/// the resume cursor.
#[tokio::test]
async fn the_heartbeat_reports_the_tail_without_moving_the_cursor() {
    let (mut active, harness) = active(Vec::new(), 4, 8, false, Duration::from_millis(5));
    harness.tail(9);
    assert_eq!(
        active.next_frame().await,
        Some(StreamFrame::Heartbeat { last_item_seq: 9 })
    );
    assert_eq!(active.last_seq(), 4, "a heartbeat is not a delivered row");
}

/// `Delta` and `Raw` frames are delivered but are not a resume position.
#[tokio::test]
async fn non_item_frames_do_not_move_the_cursor() {
    let delta = StreamEvent::Delta(crate::domain::ItemDelta {
        id: "itim_delta".to_owned(),
        item_id: "itim_delta".to_owned(),
        kind: ItemKind::Message,
        source: ItemSource::root(),
        payload: json!({ "delta": true, "text": "hel" }),
        created_at: "2026-01-01T00:00:00Z".to_owned(),
    });
    let raw = StreamEvent::Raw(RawFrame {
        event: "agent.session.future".to_owned(),
        id: Some(11),
        data: "{}".to_owned(),
    });
    let (mut active, harness) = active(
        vec![delta.clone(), raw.clone()],
        10,
        8,
        false,
        Duration::ZERO,
    );
    assert_eq!(active.next_frame().await, Some(StreamFrame::Event(delta)));
    assert_eq!(active.next_frame().await, Some(StreamFrame::Event(raw)));
    assert_eq!(active.last_seq(), 10, "neither frame is persisted");
    harness.sender.send(item(12)).expect("item");
    assert_eq!(
        active.next_frame().await,
        Some(StreamFrame::Event(item(12)))
    );
}

/// A generation end with a reason becomes one terminal gap before EOF; the
/// range is the upper bound between the last delivered row and the tail.
#[tokio::test]
async fn an_ended_generation_reports_its_reason_before_eof() {
    let (mut active, harness) = active(Vec::new(), 0, 8, true, Duration::ZERO);
    harness.sender.send(item(7)).expect("item");
    harness.tail(9);
    assert_eq!(active.next_frame().await, Some(StreamFrame::Event(item(7))));

    harness
        .end
        .as_ref()
        .expect("ending subscription")
        .send(Some(GapReason::Deleted))
        .expect("end reason");
    assert_eq!(
        active.next_frame().await,
        Some(StreamFrame::Gap {
            from_seq: 8,
            to_seq: 9,
            reason: GapReason::Deleted,
        })
    );
    assert_eq!(active.next_frame().await, None);
}

/// Without a written reason (the process simply goes away) the stream is a
/// plain EOF: a gap would claim a loss that did not happen.
#[tokio::test]
async fn an_ended_generation_without_a_reason_is_a_plain_eof() {
    let (mut active, harness) = active(Vec::new(), 0, 8, true, Duration::ZERO);
    drop(harness.end);
    assert_eq!(active.next_frame().await, None);
}

/// The last reader dropping must not keep anything alive: the state machine
/// owns only a receiver, so the writer side and the turn are untouched.
#[tokio::test]
async fn dropping_the_subscription_leaves_the_writer_alive() {
    let (active, harness) = active(Vec::new(), 0, 8, false, Duration::ZERO);
    drop(active);
    assert_eq!(
        harness.sender.receiver_count(),
        0,
        "the reader released its channel slot"
    );
    assert!(
        harness.sender.send(item(1)).is_err(),
        "the writer observes no readers"
    );
}
