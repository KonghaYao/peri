//! UI projections of the builtin Board. Intentionally exclude run credentials,
//! consumer metadata and execution inputs from the ACP wire.
use serde::{Deserialize, Serialize};

/// Maximum active exception tasks returned by `BoardStatus(view="summary")`.
///
/// Tasks are ordered by state priority (failed, blocked, claimed) and bounded
/// so the default model-visible status view stays small.
pub const SUMMARY_TASK_LIMIT: usize = 6;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    pub total: u64,
    pub waiting: u64,
    pub ready: u64,
    pub claimed: u64,
    pub blocked: u64,
    pub completed: u64,
    pub failed: u64,
    pub canceled: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub text: String,
    pub state: String,
    pub actor: Option<String>,
    #[serde(default)]
    pub needs: Vec<String>,
    pub reason: Option<String>,
    pub result: Option<String>,
    pub created_at: Option<String>,
    #[serde(default)]
    pub replies: u64,
    pub elapsed_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    #[serde(default)]
    pub channel: String,
    pub counts: Counts,
    /// Active exception tasks (failed, blocked, claimed) in that priority
    /// order, capped at [`SUMMARY_TASK_LIMIT`]. Remaining states are reflected
    /// in `counts` only.
    pub tasks: Vec<Task>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tasks {
    pub tasks: Vec<Task>,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: String,
    pub actor: String,
    pub text: String,
    pub created_at: Option<String>,
    pub task_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Messages {
    pub unread: Option<u64>,
    #[serde(default)]
    pub tasks: Vec<Task>,
    pub messages: Vec<Message>,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    #[serde(rename = "taskId")]
    pub task_id: Option<String>,
    pub actor: String,
    pub employment: String,
    pub state: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Members {
    pub members: Vec<Member>,
    pub cursor: Option<String>,
}
