//! Public Board views for the ACP client. Credentials, tool arguments and raw
//! service metadata stay in the host.
use serde::{Deserialize, Serialize};

/// Project task channel read by both the consumer and the session view.
pub mod evidence;

pub const CHANNEL: &str = "work";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Worker {
    pub session_id: String,
    pub agent_id: String,
    pub activity: Option<String>,
    pub started_at: Option<String>,
    pub elapsed_ms: u64,
    pub attempt: u64,
    pub active: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub text: String,
    pub state: String,
    /// Legacy compact label. The claimant and assignee can be different.
    pub actor: Option<String>,
    #[serde(default)]
    pub creator: String,
    #[serde(default)]
    pub owner: String,
    pub assignee: Option<String>,
    pub claimant: Option<String>,
    pub kind: Option<String>,
    #[serde(default)]
    pub verdict: Option<String>,
    #[serde(default)]
    pub epoch: u64,
    pub revision_reason: Option<String>,
    pub worker: Option<Worker>,
    #[serde(default)]
    pub needs: Vec<String>,
    pub reason: Option<String>,
    pub result: Option<String>,
    pub created_at: Option<String>,
    #[serde(default)]
    pub replies: u64,
}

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

/// The whole visible work channel, independent of filters and pagination.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overview {
    pub counts: Counts,
    pub attention: Vec<Task>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tasks {
    pub tasks: Vec<Task>,
    pub cursor: Option<String>,
    /// Older vb builds only return the visible page.
    pub overview: Option<Overview>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityEvent {
    pub id: String,
    pub task_id: String,
    pub kind: String,
    pub actor: Option<String>,
    pub text: String,
    pub created_at: String,
    pub epoch: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    pub events: Vec<ActivityEvent>,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: String,
    pub actor: String,
    pub text: String,
    pub created_at: Option<String>,
    pub thread_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Messages {
    pub unread: Option<u64>,
    pub messages: Vec<Message>,
    pub cursor: Option<String>,
    /// Thread root metadata when the selected task is not on the task page.
    pub task: Option<Task>,
}
