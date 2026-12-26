//! Storage errors must not expose note content or identifiers from another scope.
use crate::domain::{ErrorCode, ErrorKind, SwarmError};
use crate::store::{store_failure, StoreError};

pub(crate) fn catalog_error(error: StoreError) -> SwarmError {
    match error {
        StoreError::NotFound(_) => SwarmError::new(
            ErrorKind::NotFound,
            ErrorCode::UnknownStoreResource,
            "store, member or note not found in this scope",
        ),
        StoreError::Conflict(_) => SwarmError::new(
            ErrorKind::Conflict,
            ErrorCode::StoreConflict,
            "store resource already exists or revision has changed",
        ),
        other => store_failure("agent_store_catalog", other),
    }
}
