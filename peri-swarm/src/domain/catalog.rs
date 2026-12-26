//! Public store records. Store kind and note ownership belong to the lookup
//! scope and are never supplied as editable fields.
use super::UpdateField;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreKind {
    History,
    Memory,
}

impl StoreKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::History => "history",
            Self::Memory => "memory",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreInfo {
    pub id: String,
    pub name: Option<String>,
    pub metadata: Option<BTreeMap<String, String>>,
    pub created_at: i64,
}

#[derive(Clone, Debug, Default)]
pub struct StorePatch {
    pub name: UpdateField<String>,
    pub metadata: UpdateField<BTreeMap<String, String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct StoreCursor {
    pub at: i64,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteMetadata {
    pub id: String,
    pub path: String,
    pub revision: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryNote {
    #[serde(flatten)]
    pub meta: NoteMetadata,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreMember {
    pub cursor: StoreCursor,
    pub root_session_id: String,
}

pub mod validation;
