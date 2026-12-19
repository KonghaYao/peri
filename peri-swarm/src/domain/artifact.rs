//! Session artifact projections and the shared storage window.
//!
//! The official shape is `SessionArtifactResource` (`agent.session.artifact`).
//! Peri artifacts are explicit uploads, not files published by a hosted turn:
//! the contract synthesizes the official required fields from the stored row
//! plus the owning session, and reads `size_bytes` from the live blob store.
//! Only the approved nine columns live in `swarm_artifacts`; blob size, content
//! type and ETag are never persisted in PostgreSQL.

use serde::Serialize;
use serde_json::Value;

use super::ItemOrder;

pub const ARTIFACT_OBJECT: &str = "agent.session.artifact";
pub const ARTIFACT_DELETED_OBJECT: &str = "agent.session.artifact.deleted";
pub const ARTIFACT_ID_PREFIX: &str = "art_";

/// `swarm_artifacts.name` check: `octet_length(name) BETWEEN 1 AND 255`.
pub const MAX_ARTIFACT_NAME_BYTES: usize = 255;
/// `swarm_artifacts.source` check: `char_length(source) BETWEEN 1 AND 64`.
pub const MAX_ARTIFACT_SOURCE_CHARS: usize = 64;
/// `swarm_artifacts.idempotency_key` check: 1..=128 characters.
pub const MAX_ARTIFACT_IDEMPOTENCY_KEY_CHARS: usize = 128;
/// Bound on the JSON metadata header/object so one artifact row stays small.
pub const MAX_ARTIFACT_METADATA_BYTES: usize = 8 * 1024;
/// `source` recorded for an explicit upload without a caller-supplied kind.
pub const DEFAULT_ARTIFACT_SOURCE: &str = "upload";

/// Official `SessionArtifactResource` (`additionalProperties: false`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct OfficialArtifact {
    pub id: String,
    pub object: String,
    pub session_id: String,
    pub environment_id: String,
    pub turn_id: String,
    pub path: String,
    pub size_bytes: i64,
    pub created_at: i64,
}

/// Official `SessionArtifactListResource`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct OfficialArtifactList {
    pub object: String,
    pub data: Vec<OfficialArtifact>,
    pub first_id: Option<String>,
    pub last_id: Option<String>,
    pub has_more: bool,
}

impl OfficialArtifactList {
    #[must_use]
    pub fn new(data: Vec<OfficialArtifact>, has_more: bool) -> Self {
        let first_id = data.first().map(|artifact| artifact.id.clone());
        let last_id = data.last().map(|artifact| artifact.id.clone());
        Self {
            object: "list".to_owned(),
            data,
            first_id,
            last_id,
            has_more,
        }
    }

    #[must_use]
    pub fn empty() -> Self {
        Self::new(Vec::new(), false)
    }
}

/// Official `DeletedSessionArtifactResource`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct OfficialArtifactDeleted {
    pub id: String,
    pub object: String,
    pub deleted: bool,
}

impl OfficialArtifactDeleted {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            object: ARTIFACT_DELETED_OBJECT.to_owned(),
            deleted: true,
        }
    }
}

/// One `swarm_artifacts` row (approved schema v5, nine columns).
#[derive(Clone, Debug, PartialEq)]
pub struct ArtifactRow {
    pub artifact_id: String,
    pub logical_id: String,
    pub name: String,
    pub sha256: String,
    pub metadata: serde_json::Map<String, Value>,
    pub source: String,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub idempotency_key: Option<String>,
}

/// `GET /v1/agents/sessions/{session_id}/artifacts` query window.
///
/// `after` is the official artifact-id cursor and is exclusive in the selected
/// order. The order is `(created_at, artifact_id)`, unique because `artifact_id`
/// breaks timestamp ties. `environment_id` filters against the environment the
/// owning session projects; it is not stored on the row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArtifactsWindow {
    pub order: ItemOrder,
    pub after: Option<String>,
    pub limit: u32,
    pub environment_id: Option<String>,
}

impl ArtifactsWindow {
    pub const DEFAULT_LIMIT: u32 = 20;
    pub const MAX_LIMIT: u32 = 100;

    /// Rows to fetch: `limit + 1`, the truncation probe.
    #[must_use]
    pub fn fetch_limit(&self) -> u32 {
        self.limit.saturating_add(1)
    }
}
