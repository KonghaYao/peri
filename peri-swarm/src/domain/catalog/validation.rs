//! Shared validation for REST and tools writing into the same catalog.
//! A note path is an opaque key, never a host file name.

use serde_json::json;
use uuid::Uuid;

use super::{MemoryNote, NoteMetadata, StoreKind};
use crate::domain::{official::unix_now, SwarmError};

/// Match the gateway's other registry surfaces, bounding each list response.
const MAX_NAME_BYTES: usize = 256;
/// Keep the (store_id, path) index key within PostgreSQL's btree tuple limit.
const MAX_PATH_BYTES: usize = 2048;
/// OpenAPI specifies a character count, not the UTF-8 encoded size.
pub const MAX_CONTENT_CHARS: usize = 1_048_576;

fn field_error(field: &str, message: &str) -> SwarmError {
    SwarmError::invalid_input(message).with_details(json!({ "field": field }))
}

fn validate_key(field: &str, text: &str, max: usize) -> Result<(), SwarmError> {
    if text.contains('\0') || text.len() > max {
        return Err(field_error(
            field,
            &format!("{field} must fit in {max} UTF-8 bytes and contain no NUL"),
        ));
    }
    Ok(())
}

pub fn validate_name(name: &str) -> Result<(), SwarmError> {
    validate_key("name", name, MAX_NAME_BYTES)
}

pub fn validate_path(path: &str) -> Result<(), SwarmError> {
    validate_key("path", path, MAX_PATH_BYTES)
}

pub fn validate_content(content: &str) -> Result<(), SwarmError> {
    if content.contains('\0') || content.chars().count() > MAX_CONTENT_CHARS {
        return Err(field_error(
            "content",
            &format!("content must have at most {MAX_CONTENT_CHARS} characters and contain no NUL"),
        ));
    }
    Ok(())
}

impl StoreKind {
    #[must_use]
    pub fn new_id(self) -> String {
        let prefix = match self {
            Self::History => "histstore_",
            Self::Memory => "memstore_",
        };
        format!("{prefix}{}", Uuid::now_v7().simple())
    }
}

impl MemoryNote {
    #[must_use]
    pub(crate) fn new_id() -> String {
        format!("note_{}", Uuid::now_v7().simple())
    }

    pub fn new(path: String, content: String) -> Result<Self, SwarmError> {
        validate_path(&path)?;
        validate_content(&content)?;
        let now = unix_now();
        Ok(Self {
            meta: NoteMetadata {
                id: Self::new_id(),
                path,
                revision: 1,
                created_at: now,
                updated_at: now,
            },
            content,
        })
    }
}
