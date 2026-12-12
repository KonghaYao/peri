//! SSE frames for the actor→gateway hop (S5).
//!
//! The actor serves `GET /events` as `text/event-stream`; the gateway adapter
//! reads that stream and re-emits the same events through its own SSE response.
//! This module is the single definition of the hop's wire format: one encoder
//! used by the actor, one incremental parser used by the gateway.
//!
//! Only `item` frames carry an SSE `id` (the persisted `seq`); a live `item`
//! frame is a delta without `seq` and therefore without `id`, and `turn`, the
//! official `agent.session.*` frames and `gap` are not persisted, matching the
//! public contract (`design §2.5`). Official frames travel under their own
//! event name (`event_type()`), so the gateway hop preserves them verbatim.
//! A frame this build cannot decode (an unknown event name, or a payload that
//! fails to parse) travels as [`StreamEvent::Raw`] instead of disappearing, and
//! encoding a `Raw` frame reproduces the original bytes.
//!
//! A lagging subscription is told once (`gap`, carrying its reason) and then
//! closed by both SSE writers: the dropped events may include a turn terminal,
//! and silently continuing would leave an official SDK waiting forever.

use serde_json::{json, Value};

use crate::domain::{
    GapReason, ItemDelta, ItemView, OfficialEvent, RawFrame, StreamEvent, TurnEvent,
};

pub const EVENT_ITEM: &str = "item";
pub const EVENT_TURN: &str = "turn";
pub const EVENT_GAP: &str = "gap";
/// SSE event-name of the official failure frame; unlike the other official
/// frames it has no `agent.session.` prefix.
pub const EVENT_ERROR: &str = "error";
/// SSE event-name prefix of the official Agents API event family.
pub const OFFICIAL_PREFIX: &str = "agent.session.";
/// Transport progress between the actor and the gateway; not a domain event.
pub const EVENT_HEARTBEAT: &str = "heartbeat";

/// One decoded SSE frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub event: String,
    pub id: Option<u64>,
    pub data: String,
}

impl Frame {
    /// Decode a frame into the domain event the gateway forwards.
    ///
    /// Heartbeats are transport progress, not events, and are ignored. Every
    /// other frame is either decoded or returned as [`StreamEvent::Raw`] with
    /// its original name, id and payload: dropping an undecodable frame would
    /// hide a newer actor's event family from the public stream.
    ///
    /// The `item` event carries two shapes on the same name: a persisted
    /// [`ItemView`] (it has `seq` and an SSE `id`) and a live [`ItemDelta`] (no
    /// `seq`). The payload is parsed once and dispatched on the presence of
    /// `seq`, not by a failed deserialize.
    #[must_use]
    pub fn into_stream_event(self) -> Option<StreamEvent> {
        if self.event == EVENT_HEARTBEAT {
            return None;
        }
        match self.decode() {
            Some(event) => Some(event),
            None => Some(StreamEvent::Raw(RawFrame {
                event: self.event,
                id: self.id,
                data: self.data,
            })),
        }
    }

    /// `None` for a frame this build cannot decode; the caller passes it
    /// through verbatim.
    fn decode(&self) -> Option<StreamEvent> {
        match self.event.as_str() {
            EVENT_ITEM => {
                let value: Value = serde_json::from_str(&self.data).ok()?;
                if value.get("seq").is_some() {
                    serde_json::from_value::<ItemView>(value)
                        .ok()
                        .map(StreamEvent::Item)
                } else {
                    serde_json::from_value::<ItemDelta>(value)
                        .ok()
                        .map(StreamEvent::Delta)
                }
            }
            EVENT_TURN => serde_json::from_str::<TurnEvent>(&self.data)
                .ok()
                .map(StreamEvent::Turn),
            EVENT_GAP => {
                let value: Value = serde_json::from_str(&self.data).ok()?;
                let from_seq = value.get("fromSeq")?.as_u64()?;
                let to_seq = value.get("toSeq")?.as_u64()?;
                // An absent or unknown reason reads as `lag` (D3): the frame
                // stays terminal instead of degrading into a raw passthrough.
                let reason = value
                    .get("reason")
                    .and_then(|reason| serde_json::from_value::<GapReason>(reason.clone()).ok())
                    .unwrap_or_default();
                Some(StreamEvent::Gap {
                    from_seq,
                    to_seq,
                    reason,
                })
            }
            event if event.starts_with(OFFICIAL_PREFIX) || event == EVENT_ERROR => {
                serde_json::from_str::<OfficialEvent>(&self.data)
                    .ok()
                    .map(StreamEvent::Official)
            }
            _ => None,
        }
    }
}

/// Encodes domain events as SSE frames, dropping items at or below the cursor.
#[derive(Debug)]
pub struct FrameWriter {
    last_seq: u64,
}

impl FrameWriter {
    #[must_use]
    pub fn new(after: u64) -> Self {
        Self { last_seq: after }
    }

    /// `None` when the frame is a duplicate of an already delivered item.
    pub fn render(&mut self, event: &StreamEvent) -> Option<String> {
        match event {
            StreamEvent::Item(item) => {
                if item.seq <= self.last_seq {
                    return None;
                }
                self.last_seq = item.seq;
                Some(frame(
                    EVENT_ITEM,
                    Some(item.seq),
                    &serde_json::to_string(item).ok()?,
                ))
            }
            // Not persisted, so it cannot carry an SSE `id` or move `last_seq`:
            // the cursor only advances on durable rows.
            StreamEvent::Delta(delta) => {
                Some(frame(EVENT_ITEM, None, &serde_json::to_string(delta).ok()?))
            }
            StreamEvent::Turn(turn) => {
                Some(frame(EVENT_TURN, None, &serde_json::to_string(turn).ok()?))
            }
            StreamEvent::Official(event) => Some(frame(
                event.event_type(),
                None,
                &serde_json::to_string(event).ok()?,
            )),
            // A frame this build cannot decode crosses the hop untouched.
            StreamEvent::Raw(raw) => Some(frame(&raw.event, raw.id, &raw.data)),
            StreamEvent::Gap {
                from_seq,
                to_seq,
                reason,
            } => Some(self.render_gap(*from_seq, *to_seq, *reason)),
        }
    }

    /// Frame for a terminal `gap`, including its reason.
    #[must_use]
    pub fn render_gap(&self, from_seq: u64, to_seq: u64, reason: GapReason) -> String {
        frame(
            EVENT_GAP,
            None,
            &json!({ "fromSeq": from_seq, "toSeq": to_seq, "reason": reason }).to_string(),
        )
    }
}

fn frame(event: &str, id: Option<u64>, data: &str) -> String {
    let mut frame = String::new();
    frame.push_str("event: ");
    frame.push_str(event);
    frame.push('\n');
    if let Some(id) = id {
        frame.push_str("id: ");
        frame.push_str(&id.to_string());
        frame.push('\n');
    }
    for line in data.split('\n') {
        frame.push_str("data: ");
        frame.push_str(line);
        frame.push('\n');
    }
    frame.push('\n');
    frame
}

/// Incremental `text/event-stream` parser.
///
/// Chunk boundaries are arbitrary: a frame can be split at any byte, so bytes
/// are buffered until the blank-line terminator arrives.
#[derive(Debug, Default)]
pub struct FrameParser {
    buffer: Vec<u8>,
    line_start: usize,
    failed: bool,
}

// Independent of network chunk size. Envelopes may contain several escaped
// 1 MiB item payloads. A missing separator must never grow a buffer forever.
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

impl FrameParser {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn failed(&self) -> bool {
        self.failed
    }

    /// One pass, including byte-at-a-time streams. Keep an incomplete line,
    /// consume CRLF and LF across chunk boundaries, never rescan old chunks.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<Frame> {
        let mut frames = Vec::new();
        if self.failed {
            return frames;
        }
        for part in chunk.split_inclusive(|byte| *byte == b'\n') {
            if self.buffer.len().saturating_add(part.len()) > MAX_FRAME_BYTES {
                self.failed = true;
                self.buffer = Vec::new();
                break;
            }
            self.buffer.extend_from_slice(part);
            if !part.ends_with(b"\n") {
                break;
            }
            let line = &self.buffer[self.line_start..];
            if line == b"\n" || line == b"\r\n" {
                let Ok(text) = std::str::from_utf8(&self.buffer[..self.line_start]) else {
                    self.failed = true;
                    self.buffer = Vec::new();
                    break;
                };
                if let Some(frame) = parse_block(text) {
                    frames.push(frame);
                }
                self.buffer.clear();
                if self.buffer.capacity() > 64 * 1024 {
                    self.buffer = Vec::new();
                }
                self.line_start = 0;
            } else {
                self.line_start = self.buffer.len();
            }
        }
        frames
    }
}

fn parse_block(text: &str) -> Option<Frame> {
    let mut has_data = false;
    let mut event = None;
    let mut id = None;
    let mut data = String::new();
    for line in text.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => event = Some(value.to_owned()),
            "id" => id = value.parse::<u64>().ok(),
            "data" => {
                if has_data {
                    data.push('\n');
                }
                has_data = true;
                data.push_str(value);
            }
            _ => {}
        }
    }
    // A block without an event name and without data is a comment/keepalive,
    // not a frame. A data-only block is an SSE `message` frame: decoding it as
    // `Raw` keeps it on the public stream instead of dropping it here.
    if event.is_none() && !has_data {
        return None;
    }
    Some(Frame {
        event: event.unwrap_or_else(|| "message".to_owned()),
        id,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{ItemKind, ItemSource, OfficialEvent, OfficialSession, SessionStatus};

    #[test]
    fn split_crlf_multibyte_and_empty_lines_keep_their_meaning() {
        let input = "event: next\r\ndata:\r\ndata: 测试\r\n\r\n: ping\n\ndata: z\n\n";
        for split in 0..=input.len() {
            let mut parser = FrameParser::new();
            let mut frames = parser.push(&input.as_bytes()[..split]);
            frames.extend(parser.push(&input.as_bytes()[split..]));
            assert_eq!(frames.len(), 2);
            assert_eq!(frames[0].data, "\n测试");
            assert_eq!(frames[1].data, "z");
            assert!(!parser.failed());
        }
    }

    #[test]
    fn bad_bytes_and_missing_separators_end_the_generation() {
        let mut parser = FrameParser::new();
        assert_eq!(
            parser
                .push(b"data: x\n\ndata: \xff\n\ndata: lost\n\n")
                .len(),
            1
        );
        assert!(parser.failed());
        let mut parser = FrameParser::new();
        for _ in 0..=MAX_FRAME_BYTES / 65536 {
            parser.push(&[b'x'; 65536]);
        }
        assert!(parser.failed());
        assert_eq!(parser.buffer.capacity(), 0);
    }

    fn item(seq: u64) -> ItemView {
        ItemView {
            id: format!("itim_{seq}"),
            seq,
            item_id: format!("itim_{seq}"),
            kind: ItemKind::Message,
            source: ItemSource::root(),
            payload: json!({ "text": format!("item-{seq}") }),
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            truncated: false,
        }
    }

    fn delta(item_id: &str, text: &str) -> ItemDelta {
        ItemDelta {
            id: item_id.to_owned(),
            item_id: item_id.to_owned(),
            kind: ItemKind::Message,
            source: ItemSource::root(),
            payload: json!({
                "role": "assistant",
                "messageId": "msg-1",
                "text": text,
                "delta": true,
            }),
            created_at: "2026-01-01T00:00:00Z".to_owned(),
        }
    }

    #[test]
    fn encoder_and_parser_round_trip_every_event() {
        let mut writer = FrameWriter::new(0);
        let mut encoded = String::new();
        for event in [
            StreamEvent::Item(item(1)),
            StreamEvent::Turn(TurnEvent::started("req-1", "turn_1")),
            StreamEvent::Item(item(2)),
            StreamEvent::Turn(TurnEvent::completed("req-1", "turn_1", "end_turn")),
            StreamEvent::Gap {
                from_seq: 3,
                to_seq: 4,
                reason: GapReason::Lag,
            },
            StreamEvent::Raw(RawFrame {
                event: "agent.session.future".to_owned(),
                id: None,
                data: "{\"type\":\"agent.session.future\",\"n\":7}".to_owned(),
            }),
            StreamEvent::Gap {
                from_seq: 5,
                to_seq: 5,
                reason: GapReason::Deleted,
            },
        ] {
            encoded.push_str(&writer.render(&event).expect("encode"));
        }

        // Split the byte stream at arbitrary points: parsing must be
        // boundary-independent.
        let bytes = encoded.as_bytes();
        let mut parser = FrameParser::new();
        let mut decoded = Vec::new();
        for chunk in bytes.chunks(3) {
            decoded.extend(parser.push(chunk));
        }
        let events: Vec<_> = decoded
            .into_iter()
            .map(|frame| frame.into_stream_event().expect("known event"))
            .collect();
        assert_eq!(events.len(), 7);
        assert_eq!(events[0], StreamEvent::Item(item(1)));
        assert_eq!(
            events[1],
            StreamEvent::Turn(TurnEvent::started("req-1", "turn_1"))
        );
        assert_eq!(
            events[3],
            StreamEvent::Turn(TurnEvent::completed("req-1", "turn_1", "end_turn"))
        );
        assert_eq!(
            events[4],
            StreamEvent::Gap {
                from_seq: 3,
                to_seq: 4,
                reason: GapReason::Lag,
            }
        );
        assert_eq!(
            events[5],
            StreamEvent::Raw(RawFrame {
                event: "agent.session.future".to_owned(),
                id: None,
                data: "{\"type\":\"agent.session.future\",\"n\":7}".to_owned(),
            }),
            "an unknown frame crosses the hop byte-for-byte"
        );
        assert_eq!(
            events[6],
            StreamEvent::Gap {
                from_seq: 5,
                to_seq: 5,
                reason: GapReason::Deleted,
            },
            "the reason survives the hop"
        );
    }

    #[test]
    fn official_frames_keep_their_event_name_across_the_hop() {
        let mut writer = FrameWriter::new(0);
        let session = OfficialSession::new("agent-1", SessionStatus::Idle, 1, 2, None, None, None);
        let event = StreamEvent::Official(OfficialEvent::session_idle("turn_1", session));
        let encoded = writer.render(&event).expect("encode");
        assert!(
            encoded.starts_with("event: agent.session.idle\n"),
            "{encoded}"
        );
        let mut parser = FrameParser::new();
        let frame = parser.push(encoded.as_bytes()).pop().expect("frame");
        assert_eq!(frame.event, "agent.session.idle");
        assert_eq!(frame.into_stream_event(), Some(event));
    }

    #[test]
    fn error_frames_cross_the_hop_under_their_official_name() {
        let mut writer = FrameWriter::new(0);
        let event = StreamEvent::Official(OfficialEvent::error("turn_1", "agent-1", "boom"));
        let encoded = writer.render(&event).expect("encode");
        assert!(encoded.starts_with("event: error\n"), "{encoded}");
        let mut parser = FrameParser::new();
        let frame = parser.push(encoded.as_bytes()).pop().expect("frame");
        assert_eq!(frame.event, "error");
        assert_eq!(frame.into_stream_event(), Some(event));
    }

    /// A live delta frame shares the `item` event name but carries no `seq`, so
    /// it must travel without an SSE `id` and must not move the cursor: the
    /// surrounding persisted items keep their ids and order.
    #[test]
    fn delta_frames_cross_the_hop_without_an_id_and_do_not_move_the_cursor() {
        let mut writer = FrameWriter::new(0);
        let first = writer.render(&StreamEvent::Item(item(1))).expect("item 1");
        let live = writer
            .render(&StreamEvent::Delta(delta("itim_2", "hel")))
            .expect("delta");
        let second = writer.render(&StreamEvent::Item(item(2))).expect("item 2");

        assert!(first.contains("\nid: 1\n"), "{first}");
        assert!(
            !live.contains("\nid: "),
            "a delta is not persisted, so it cannot be a resume cursor: {live}"
        );
        assert!(second.contains("\nid: 2\n"), "{second}");

        let mut parser = FrameParser::new();
        let frames = parser.push(format!("{first}{live}{second}").as_bytes());
        let events: Vec<_> = frames
            .into_iter()
            .filter_map(Frame::into_stream_event)
            .collect();
        assert_eq!(
            events,
            vec![
                StreamEvent::Item(item(1)),
                StreamEvent::Delta(delta("itim_2", "hel")),
                StreamEvent::Item(item(2)),
            ],
            "no item is dropped or reordered around a delta frame"
        );
    }

    #[test]
    fn items_at_or_below_the_cursor_are_not_replayed() {
        let mut writer = FrameWriter::new(2);
        assert!(writer.render(&StreamEvent::Item(item(2))).is_none());
        assert!(writer.render(&StreamEvent::Item(item(3))).is_some());
        assert_eq!(
            writer.render_gap(4, 5, GapReason::Transport),
            "event: gap\ndata: {\"fromSeq\":4,\"toSeq\":5,\"reason\":\"transport\"}\n\n"
        );
    }

    /// An absent reason is `lag` (client compatibility, D3); an unknown reason
    /// also reads as `lag` so the frame stays terminal instead of degrading
    /// into a raw passthrough.
    #[test]
    fn a_missing_or_unknown_gap_reason_reads_as_lag() {
        for data in [
            r#"{"fromSeq":3,"toSeq":4}"#,
            r#"{"fromSeq":3,"toSeq":4,"reason":"from_the_future"}"#,
        ] {
            let frame = Frame {
                event: EVENT_GAP.to_owned(),
                id: None,
                data: data.to_owned(),
            };
            assert_eq!(
                frame.into_stream_event(),
                Some(StreamEvent::Gap {
                    from_seq: 3,
                    to_seq: 4,
                    reason: GapReason::Lag,
                }),
                "{data}"
            );
        }
    }

    /// An unknown event name and a known name with an undecodable payload both
    /// survive the hop: a newer actor never loses frames behind an older
    /// gateway.
    #[test]
    fn undecodable_frames_are_forwarded_verbatim() {
        let mut parser = FrameParser::new();
        let frames = parser.push(
            b"event: agent.session.future\ndata: {\"type\":\"agent.session.future\"}\n\n\
              event: item\nid: 9\ndata: not-json\n\n",
        );
        assert_eq!(frames.len(), 2);
        let first = frames[0].clone().into_stream_event().expect("passthrough");
        assert_eq!(
            first,
            StreamEvent::Raw(RawFrame {
                event: "agent.session.future".to_owned(),
                id: None,
                data: "{\"type\":\"agent.session.future\"}".to_owned(),
            })
        );
        let second = frames[1].clone().into_stream_event().expect("passthrough");
        assert_eq!(
            second,
            StreamEvent::Raw(RawFrame {
                event: "item".to_owned(),
                id: Some(9),
                data: "not-json".to_owned(),
            })
        );

        // Encoding the passthrough reproduces the original frames.
        let mut writer = FrameWriter::new(0);
        let rendered: String = [first, second]
            .iter()
            .map(|event| writer.render(event).expect("encode"))
            .collect();
        assert_eq!(
            rendered,
            "event: agent.session.future\ndata: {\"type\":\"agent.session.future\"}\n\n\
             event: item\nid: 9\ndata: not-json\n\n"
        );
    }

    #[test]
    fn non_event_frames_are_ignored() {
        let mut parser = FrameParser::new();
        let frames = parser.push(b"event: heartbeat\ndata: {\"lastItemSeq\":1}\n\n");
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames
                .into_iter()
                .next()
                .expect("frame")
                .into_stream_event(),
            None
        );
    }

    /// A data-only block is an SSE `message` frame; a comment-only block is not
    /// a frame at all. Neither is silently lost behind the hop.
    #[test]
    fn a_data_only_frame_defaults_to_the_sse_message_event() {
        let mut parser = FrameParser::new();
        let frames = parser.push(b": ready\n\ndata: {\"n\":1}\n\n");
        assert_eq!(frames.len(), 1, "the keepalive comment is not a frame");
        assert_eq!(frames[0].event, "message");
        assert_eq!(
            frames[0].clone().into_stream_event(),
            Some(StreamEvent::Raw(RawFrame {
                event: "message".to_owned(),
                id: None,
                data: "{\"n\":1}".to_owned(),
            }))
        );
    }
}
