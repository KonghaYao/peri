//! OpenAPI 3.2 `itemSchema` model for the gateway SSE stream.
//!
//! Each item is one rendered SSE frame: `event`, optional `id` (persisted
//! `item` rows only) and JSON `data`. `contentSchema` maps that string back to
//! the exact payload type, and the `item` frame keeps both persisted
//! [`ItemView`] and live [`ItemDelta`] payloads in a single `oneOf`.

use utoipa::openapi::schema::Type;
use utoipa::openapi::{ObjectBuilder, OneOfBuilder, Ref, RefOr, Schema};
use utoipa::{PartialSchema, ToSchema};

use crate::domain::{
    CreateSessionResponse, GapReason, ItemDelta, ItemView, OfficialEvent, TurnEvent,
};

/// Official event names, matching `OfficialEvent`'s serde `type` tag.
pub const OFFICIAL_EVENT_NAMES: [&str; 16] = [
    "agent.session.created",
    "agent.session.in_progress",
    "agent.session.turn.created",
    "agent.session.turn.in_progress",
    "agent.session.turn.item.added",
    "agent.session.turn.item.done",
    "agent.session.turn.content_part.added",
    "agent.session.turn.content_part.done",
    "agent.session.turn.output_text.delta",
    "agent.session.turn.output_text.done",
    "agent.session.turn.completed",
    "agent.session.turn.failed",
    "agent.session.requires_action",
    "agent.session.idle",
    "agent.session.failed",
    "error",
];

fn single_event(name: &str) -> RefOr<Schema> {
    ObjectBuilder::new()
        .schema_type(Type::String)
        .enum_values(Some(vec![name]))
        .into()
}

fn event_enum(names: &[&str]) -> RefOr<Schema> {
    ObjectBuilder::new()
        .schema_type(Type::String)
        .enum_values(Some(names.to_vec()))
        .into()
}

fn json_data<T: ToSchema>() -> RefOr<Schema> {
    ObjectBuilder::new()
        .schema_type(Type::String)
        .content_media_type("application/json")
        .content_schema(Some(Ref::from_schema_name(T::name())))
        .into()
}

fn frame(event: RefOr<Schema>, data: RefOr<Schema>, id: bool, description: &str) -> RefOr<Schema> {
    let mut builder = ObjectBuilder::new()
        .schema_type(Type::Object)
        .description(Some(description))
        .property("event", event)
        .property("data", data)
        .required("event")
        .required("data");
    if id {
        builder = builder.property(
            "id",
            ObjectBuilder::new()
                .schema_type(Type::String)
                .description(Some("SSE id. Present only on persisted item frames.")),
        );
    }
    builder.into()
}

fn item_frame() -> RefOr<Schema> {
    frame(
        single_event("item"),
        ObjectBuilder::new()
            .schema_type(Type::String)
            .content_media_type("application/json")
            .content_schema(Some(
                OneOfBuilder::new()
                    .item(Ref::from_schema_name("ItemView"))
                    .item(Ref::from_schema_name("ItemDelta")),
            ))
            .description(Some(
                "Persisted ItemView (`id` present, `seq` field) or live delta ItemDelta (`id` absent, no `seq`).",
            ))
            .into(),
        true,
        "Persisted item row or live delta; same event name, distinguished by the `seq` field and SSE `id`.",
    )
}

fn turn_frame() -> RefOr<Schema> {
    frame(
        single_event("turn"),
        json_data::<TurnEvent>(),
        false,
        "Gateway turn lifecycle: started, completed or failed.",
    )
}

fn gap_frame() -> RefOr<Schema> {
    frame(
        single_event("gap"),
        json_data::<GapPayload>(),
        false,
        "Terminal subscription gap; reconnect from the last persisted item seq.",
    )
}

fn heartbeat_frame() -> RefOr<Schema> {
    frame(
        single_event("heartbeat"),
        json_data::<HeartbeatPayload>(),
        false,
        "Periodic keepalive carrying the session's current maximum item seq.",
    )
}

fn session_frame() -> RefOr<Schema> {
    frame(
        single_event("session"),
        json_data::<CreateSessionResponse>(),
        false,
        "Initial frame of POST /v1/agents/sessions?stream=true only; never emitted by GET .../events.",
    )
}

fn official_frame() -> RefOr<Schema> {
    frame(
        event_enum(&OFFICIAL_EVENT_NAMES),
        ObjectBuilder::new()
            .schema_type(Type::String)
            .content_media_type("application/json")
            .content_schema(Some(Ref::from_schema_name("OfficialEvent")))
            .description(Some(
                "JSON-encoded OfficialEvent. When include_obfuscation is enabled, the JSON object also carries a connection-local `obfuscation` string.",
            ))
            .into(),
        false,
        "Official AgentSessionEvent frame; event name equals the payload `type` field.",
    )
}

fn raw_frame() -> RefOr<Schema> {
    frame(
        ObjectBuilder::new()
            .schema_type(Type::String)
            .description(Some(
                "Opaque event name forwarded verbatim from a newer actor frame.",
            ))
            .into(),
        ObjectBuilder::new()
            .schema_type(Type::String)
            .description(Some(
                "Raw data payload forwarded verbatim; not necessarily JSON.",
            ))
            .into(),
        true,
        "Decode-failure passthrough frame; never generated by current gateway events.",
    )
}

/// One SSE frame of the gateway stream (`text/event-stream` item schema).
pub struct SseFrame;
/// Persisted `item` or live delta frame.
pub struct SseItemFrame;
/// Gateway `turn` frame.
pub struct SseTurnFrame;
/// Terminal `gap` frame.
pub struct SseGapFrame;
/// Periodic `heartbeat` frame.
pub struct SseHeartbeatFrame;
/// Initial `session` frame on streaming create.
pub struct SseSessionFrame;
/// Official `agent.session.*` / `error` frame.
pub struct SseOfficialFrame;
/// Opaque decode-failure passthrough frame.
pub struct SseRawFrame;

impl PartialSchema for SseFrame {
    fn schema() -> RefOr<Schema> {
        OneOfBuilder::new()
            .item(Ref::from_schema_name("SseItemFrame"))
            .item(Ref::from_schema_name("SseTurnFrame"))
            .item(Ref::from_schema_name("SseGapFrame"))
            .item(Ref::from_schema_name("SseHeartbeatFrame"))
            .item(Ref::from_schema_name("SseSessionFrame"))
            .item(Ref::from_schema_name("SseOfficialFrame"))
            .item(Ref::from_schema_name("SseRawFrame"))
            .description(Some("One rendered SSE frame."))
            .into()
    }
}

fn push_schema<T: ToSchema>(schemas: &mut Vec<(String, RefOr<Schema>)>) {
    schemas.push((T::name().into_owned(), T::schema()));
    <T as ToSchema>::schemas(schemas);
}

fn push_named(schemas: &mut Vec<(String, RefOr<Schema>)>, name: &str, schema: RefOr<Schema>) {
    schemas.push((name.to_owned(), schema));
}

impl ToSchema for SseFrame {
    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        push_named(schemas, "SseItemFrame", item_frame());
        push_named(schemas, "SseTurnFrame", turn_frame());
        push_named(schemas, "SseGapFrame", gap_frame());
        push_named(schemas, "SseHeartbeatFrame", heartbeat_frame());
        push_named(schemas, "SseSessionFrame", session_frame());
        push_named(schemas, "SseOfficialFrame", official_frame());
        push_named(schemas, "SseRawFrame", raw_frame());
        push_schema::<ItemView>(schemas);
        push_schema::<ItemDelta>(schemas);
        push_schema::<TurnEvent>(schemas);
        push_schema::<GapPayload>(schemas);
        push_schema::<HeartbeatPayload>(schemas);
        push_schema::<CreateSessionResponse>(schemas);
        push_schema::<OfficialEvent>(schemas);
    }
}

impl ToSchema for SseItemFrame {
    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        SseFrame::schemas(schemas);
    }
}
impl PartialSchema for SseItemFrame {
    fn schema() -> RefOr<Schema> {
        item_frame()
    }
}
impl ToSchema for SseTurnFrame {
    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        SseFrame::schemas(schemas);
    }
}
impl PartialSchema for SseTurnFrame {
    fn schema() -> RefOr<Schema> {
        turn_frame()
    }
}
impl ToSchema for SseGapFrame {
    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        SseFrame::schemas(schemas);
    }
}
impl PartialSchema for SseGapFrame {
    fn schema() -> RefOr<Schema> {
        gap_frame()
    }
}
impl ToSchema for SseHeartbeatFrame {
    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        SseFrame::schemas(schemas);
    }
}
impl PartialSchema for SseHeartbeatFrame {
    fn schema() -> RefOr<Schema> {
        heartbeat_frame()
    }
}
impl ToSchema for SseSessionFrame {
    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        SseFrame::schemas(schemas);
    }
}
impl PartialSchema for SseSessionFrame {
    fn schema() -> RefOr<Schema> {
        session_frame()
    }
}
impl ToSchema for SseOfficialFrame {
    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        SseFrame::schemas(schemas);
    }
}
impl PartialSchema for SseOfficialFrame {
    fn schema() -> RefOr<Schema> {
        official_frame()
    }
}
impl ToSchema for SseRawFrame {
    fn schemas(schemas: &mut Vec<(String, RefOr<Schema>)>) {
        SseFrame::schemas(schemas);
    }
}
impl PartialSchema for SseRawFrame {
    fn schema() -> RefOr<Schema> {
        raw_frame()
    }
}

/// `gap` frame payload (`camelCase`).
#[derive(ToSchema)]
pub struct GapPayload {
    /// First sequence the subscriber may have missed (inclusive upper bound).
    #[serde(rename = "fromSeq")]
    pub from_seq: u64,
    /// Last sequence the subscriber may have missed (upper bound).
    #[serde(rename = "toSeq")]
    pub to_seq: u64,
    /// Why the stream ended.
    pub reason: GapReason,
}

/// `heartbeat` frame payload.
#[derive(ToSchema)]
pub struct HeartbeatPayload {
    /// Session-wide current `MAX(seq)`, not the last seq delivered to this stream.
    #[serde(rename = "lastItemSeq")]
    pub last_item_seq: u64,
}
