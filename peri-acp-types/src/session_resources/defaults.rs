//! Shared default implementations for [`super::SessionResources`].

use crate::session::{MqEntry, MqFilter, MqHeader, MqWatermark};
use crate::thread::{ThreadId, WorkState};

use super::SessionResourceResult;
use super::SessionResources;

pub(super) async fn settle_work_state_after_turn<T: SessionResources + ?Sized>(
    resources: &T,
    id: &ThreadId,
) -> SessionResourceResult<bool> {
    resources.set_work_state(id, WorkState::Idle).await?;
    Ok(true)
}

pub(super) async fn mq_headers<T: SessionResources + ?Sized>(
    resources: &T,
    thread_id: &ThreadId,
    filter: MqFilter,
) -> SessionResourceResult<Vec<MqHeader>> {
    Ok(resources
        .mq_query(thread_id, filter)
        .await?
        .into_iter()
        .map(|entry| entry.header())
        .collect())
}

pub(super) async fn mq_exists<T: SessionResources + ?Sized>(
    resources: &T,
    thread_id: &ThreadId,
) -> SessionResourceResult<bool> {
    Ok(!resources
        .mq_query(thread_id, MqFilter::default())
        .await?
        .is_empty())
}

pub(super) async fn mq_watermark<T: SessionResources + ?Sized>(
    resources: &T,
    thread_id: &ThreadId,
) -> SessionResourceResult<Option<MqWatermark>> {
    Ok(resources
        .mq_query(thread_id, MqFilter::default())
        .await?
        .last()
        .map(MqEntry::watermark))
}
