//! Public views for the ACP client. Credentials and raw server metadata stay in the host.
use serde::{Deserialize, Serialize};

/// Project task channel read by both the consumer and the session view.
pub const CHANNEL: &str = "work";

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
    pub thread_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Messages {
    pub unread: Option<u64>,
    pub messages: Vec<Message>,
    pub cursor: Option<String>,
}
