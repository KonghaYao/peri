//! Optional atomic promotion of an excluded, empty Full summary reservation.

use crate::messages::BaseMessage;
use crate::projection::MessageProjectionDirective;
use crate::store::{CompactionChange, MessageFlags};
use crate::thread::ThreadId;

use super::SessionResourceResult;

/// Non-executable even after rewind. An interrupted reservation never needs replay.
pub fn compact_slot_flags() -> MessageFlags {
    MessageFlags {
        excluded: true,
        projection: Some(MessageProjectionDirective {
            recovery_only: true,
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[async_trait::async_trait]
pub trait CompactSlotWriter: Send + Sync {
    /// Replace only the still-empty, excluded slot with this id. Apply its visibility,
    /// prefix exclusions and any live recovery message in the same transaction.
    async fn activate(
        &self,
        id: &ThreadId,
        summary: &BaseMessage,
        change: &CompactionChange,
    ) -> SessionResourceResult<()>;
}
