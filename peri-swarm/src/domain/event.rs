use serde::{Deserialize, Serialize};

use crate::domain::item::{ItemDelta, ItemView};
use crate::domain::official::OfficialEvent;

/// Turn lifecycle event carried by SSE `event: turn` (`design §2.5`).
///
/// `turnId` is the internal turn identity derived from the persisted user item
/// that opened the turn; it is stable in backlog replay. It is not the official
/// `turn_id` (see [`OfficialEvent`]) and not an ACP `messageId`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum TurnEvent {
    Started {
        #[serde(rename = "requestId")]
        request_id: String,
        #[serde(rename = "turnId")]
        turn_id: String,
    },
    Completed {
        #[serde(rename = "requestId")]
        request_id: String,
        #[serde(rename = "turnId")]
        turn_id: String,
        #[serde(rename = "stopReason")]
        stop_reason: String,
    },
    Failed {
        #[serde(rename = "requestId")]
        request_id: String,
        #[serde(rename = "turnId")]
        turn_id: String,
        error: TurnFailure,
    },
}

impl TurnEvent {
    #[must_use]
    pub fn started(request_id: impl Into<String>, turn_id: impl Into<String>) -> Self {
        Self::Started {
            request_id: request_id.into(),
            turn_id: turn_id.into(),
        }
    }

    #[must_use]
    pub fn completed(
        request_id: impl Into<String>,
        turn_id: impl Into<String>,
        stop_reason: impl Into<String>,
    ) -> Self {
        Self::Completed {
            request_id: request_id.into(),
            turn_id: turn_id.into(),
            stop_reason: stop_reason.into(),
        }
    }

    #[must_use]
    pub fn failed(
        request_id: impl Into<String>,
        turn_id: impl Into<String>,
        code: i64,
        message: impl Into<String>,
    ) -> Self {
        Self::Failed {
            request_id: request_id.into(),
            turn_id: turn_id.into(),
            error: TurnFailure {
                code,
                message: message.into(),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct TurnFailure {
    pub code: i64,
    pub message: String,
}

/// Why a subscription ended with a `gap` frame (D3).
///
/// A `gap` is always the last frame of its stream and the client resumes from
/// the last persisted `seq` it rendered, so the reason is diagnostic: it tells
/// a reconnect whether to expect the session (transport/lag) or not
/// (deleted/host gone). The field is optional on the wire and a missing
/// `reason` reads as [`GapReason::Lag`], which keeps older clients and older
/// gateways compatible.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum GapReason {
    /// This reader fell behind the broadcast channel.
    #[default]
    Lag,
    /// The actor→gateway transport failed or ended unexpectedly.
    Transport,
    /// The host that owned the generation went away (replaced or stopped).
    HostGone,
    /// The session was deleted.
    Deleted,
    /// A capacity limit ended the stream.
    Capacity,
}

/// A frame the actor→gateway hop could not decode.
///
/// It is re-emitted verbatim instead of being dropped: a newer actor may emit
/// an event family an older gateway does not know yet, and silently discarding
/// it would hide a real event from the public stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawFrame {
    /// SSE event name.
    pub event: String,
    /// SSE `id`, when the frame carried a numeric one.
    pub id: Option<u64>,
    /// Payload exactly as it crossed the hop.
    pub data: String,
}

/// Everything the SSE layer can emit for a session.
///
/// Only [`StreamEvent::Item`] carries a persisted `seq`; it is the only event
/// that advances `Last-Event-ID`. [`StreamEvent::Delta`] is a live-only chunk of
/// an assistant/thought stream: it has no `seq` and never becomes a row, so a
/// client cannot resume from it. `turn`/`gap`/official/raw frames have no
/// persisted position either, because `swarm_items` is the single replayable
/// record (`design §6.1`). Official frames are additive: the gateway's own
/// `item`/`turn` frames stay.
///
/// `Official` is the largest variant (the SDK's full turn/session snapshot).
/// Boxing it would push indirection into every match site for a frame emitted a
/// handful of times per turn; the enum carries the size instead.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum StreamEvent {
    Item(ItemView),
    /// Live chunk of a stream whose merged `Item` row is written at turn end.
    Delta(ItemDelta),
    Turn(TurnEvent),
    Official(OfficialEvent),
    Raw(RawFrame),
    Gap {
        from_seq: u64,
        to_seq: u64,
        reason: GapReason,
    },
}

impl StreamEvent {
    #[must_use]
    pub fn item_seq(&self) -> Option<u64> {
        match self {
            Self::Item(item) => Some(item.seq),
            Self::Delta(_)
            | Self::Turn(_)
            | Self::Official(_)
            | Self::Raw(_)
            | Self::Gap { .. } => None,
        }
    }
}
