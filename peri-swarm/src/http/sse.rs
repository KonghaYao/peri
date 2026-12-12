use std::collections::VecDeque;
use std::convert::Infallible;
use std::time::Duration;

use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::HeaderValue;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use futures::Stream;
use serde_json::json;

use super::request::StreamOptions;
use crate::domain::{
    CreateSessionResponse, GapReason, OfficialEvent, OfficialSession, StreamEvent,
};
use crate::service::{CreateSessionResult, EventSubscription};
use crate::stream::{ActiveSubscription, StreamFrame};

/// Successful `POST /sessions` response with `stream: true`.
///
/// A real create starts with the official `agent.session.created` frame (the
/// SDK's session identity), then the gateway's own `session` frame, then the
/// first turn's live events. An idempotent attach (`created == false`) emits
/// only the custom `session` frame: it must not pretend the session was newly
/// created. The official frame always precedes any turn frame, and the `events`
/// stream never emits `agent.session.created`. The session snapshot shares
/// [`OfficialSession`] with `agent.session.idle`/`failed`.
///
/// The subscription was opened before the first turn was recorded and
/// scheduled, and this response is built from the accepted create result
/// without waiting for the turn. On the actor path the turn may start as soon
/// as the action reply is sent, so first-turn events are delivered while the
/// body is being read; if they exceed the broadcast capacity the stream reports
/// `gap` and ends (see [`event_stream`]).
pub fn create_response(
    result: &CreateSessionResult,
    subscription: EventSubscription,
    heartbeat: Duration,
    options: StreamOptions,
) -> Response {
    let session = CreateSessionResponse::new(result.session.clone(), result.created);
    // An attach (`created=false`) reuses an existing session: the official
    // `created` frame would claim the session was just created, so it is only
    // emitted for a real create. The custom `session` frame is always present.
    let mut initial = Vec::with_capacity(2);
    if result.created {
        initial.push(official_frame(
            &OfficialEvent::session_created(OfficialSession::from_session_view(&result.session)),
            options,
        ));
    }
    initial.push(json_event("session", &session));
    event_response_with_initial(subscription, heartbeat, initial, options)
}

pub fn event_response(
    subscription: EventSubscription,
    heartbeat: Duration,
    options: StreamOptions,
) -> Response {
    event_response_with_initial(subscription, heartbeat, Vec::new(), options)
}

fn event_response_with_initial(
    subscription: EventSubscription,
    heartbeat: Duration,
    initial: Vec<Event>,
    options: StreamOptions,
) -> Response {
    let stream = event_stream(subscription, heartbeat, initial, options);
    let mut response = Sse::new(stream).into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

/// Persisted backlog, then live broadcasts, with a 15 s heartbeat by default.
///
/// Only persisted `item` events carry an SSE `id` equal to `seq`; a live delta
/// frame (`StreamEvent::Delta`, same `item` event name, no `seq`) is never
/// stored, so it has no `id` and does **not** advance `Last-Event-ID`. `turn`,
/// the official `agent.session.*` frames, raw passthrough frames and `gap` are
/// not persisted in `swarm_items` either. Official frames are additive: the
/// gateway's own `item`/`turn` events stay on the stream.
///
/// Splicing, dedupe, heartbeat and the terminal `gap` live in
/// [`ActiveSubscription`]; this function only encodes [`StreamFrame`]s. A
/// subscription that falls behind the broadcast channel, loses its host or
/// generation, or whose transport fails receives one `gap` frame and the
/// stream ends. The loss may include a turn terminal, so continuing would
/// leave an official SDK waiting forever; reconnecting with the last rendered
/// item `seq` replays the dropped rows from the store. Because the dropped
/// events include unpersisted deltas, the `gap` range (`fromSeq`/`toSeq`) is an
/// **upper bound** on persisted rows, not an exact interval.
///
/// The `reason` field names why the stream ended (`lag`, `transport`,
/// `host_gone`, `deleted`, `capacity`); a client that predates it reads a
/// missing value as `lag`.
///
/// The heartbeat payload's `lastItemSeq` is the session's current
/// `MAX(seq)` (read from the shared tail), not the last seq this stream
/// delivered. It reports progress; a client resumes from an item's `seq`.
pub fn event_stream(
    subscription: EventSubscription,
    heartbeat: Duration,
    initial: Vec<Event>,
    options: StreamOptions,
) -> impl Stream<Item = Result<Event, Infallible>> {
    let state = StreamState {
        initial: initial.into(),
        active: ActiveSubscription::new(subscription, heartbeat),
    };
    futures::stream::unfold(Some(state), move |slot| async move {
        let mut state = slot?;
        if let Some(event) = state.initial.pop_front() {
            return Some((Ok(event), Some(state)));
        }
        let frame = state.active.next_frame().await?;
        Some((Ok(render(frame, options)), Some(state)))
    })
}

struct StreamState {
    initial: VecDeque<Event>,
    active: ActiveSubscription,
}

/// Encode one spliced frame as the public SSE frame.
fn render(frame: StreamFrame, options: StreamOptions) -> Event {
    match frame {
        // A persisted row is the only frame with an SSE id: it is the resume
        // cursor.
        StreamFrame::Event(StreamEvent::Item(item)) => {
            json_event("item", &item).id(item.seq.to_string())
        }
        // A live delta is not a row: no `id`, and the resume cursor must not
        // move past the last persisted item.
        StreamFrame::Event(StreamEvent::Delta(delta)) => json_event("item", &delta),
        StreamFrame::Event(StreamEvent::Turn(turn)) => json_event("turn", &turn),
        StreamFrame::Event(StreamEvent::Official(event)) => official_frame(&event, options),
        // An unknown inner frame is re-emitted with its original name and
        // payload: a newer actor feature must not vanish behind this gateway.
        StreamFrame::Event(StreamEvent::Raw(raw)) => {
            let mut event = Event::default().event(raw.event).data(raw.data);
            if let Some(id) = raw.id {
                event = event.id(id.to_string());
            }
            event
        }
        StreamFrame::Event(StreamEvent::Gap {
            from_seq,
            to_seq,
            reason,
        })
        | StreamFrame::Gap {
            from_seq,
            to_seq,
            reason,
        } => gap_event(from_seq, to_seq, reason),
        StreamFrame::Heartbeat { last_item_seq } => {
            json_event("heartbeat", &json!({ "lastItemSeq": last_item_seq }))
        }
    }
}

/// Padding is connection-local and never enters stored frames or cursor
/// identity. The random suffix fills a 32-byte block on text deltas.
fn official_frame(event: &OfficialEvent, options: StreamOptions) -> Event {
    if !options.include_obfuscation {
        return json_event(event.event_type(), event);
    }
    #[derive(serde::Serialize)]
    struct Padded<'a> {
        #[serde(flatten)]
        event: &'a OfficialEvent,
        obfuscation: &'a str,
    }
    let content_bytes = match event {
        OfficialEvent::TurnOutputTextDelta { delta, .. } => delta.len(),
        _ => 0,
    };
    let noise = uuid::Uuid::new_v4().simple().to_string();
    let obfuscation = &noise[..noise.len() - (content_bytes % noise.len())];
    json_event(event.event_type(), &Padded { event, obfuscation })
}

fn gap_event(from_seq: u64, to_seq: u64, reason: GapReason) -> Event {
    json_event(
        "gap",
        &json!({ "fromSeq": from_seq, "toSeq": to_seq, "reason": reason }),
    )
}

fn json_event<T: serde::Serialize>(name: &'static str, data: &T) -> Event {
    Event::default()
        .event(name)
        .data(serde_json::to_string(data).unwrap_or_else(|_| "{}".to_owned()))
}

#[cfg(test)]
#[path = "sse_test.rs"]
mod tests;
