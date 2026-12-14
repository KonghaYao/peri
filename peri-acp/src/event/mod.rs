//! Event mapping from ExecutorEvent to ACP SessionUpdate and peri/agent_event routing.
//!
//! [`AcpEvent`] is the DTO that replaces raw `ExecutorEvent` serialization on the
//! `peri/agent_event` channel. It contains only the fields that TUI consumers need,
//! avoiding a direct `ExecutorEvent` dependency in the TUI.

pub mod activity;
mod forwarder;
#[cfg(test)]
mod forwarder_test;
pub mod mapper;
pub mod oauth;
pub(crate) mod tool_projection;

pub(crate) use self::forwarder::{forward_eventbus, spawn_eventbus_forwarder};
pub use mapper::{map_event, MappedEvent};
pub use peri_acp_types::summary::{
    CompactFileInfoDto, StopReasonDto, TodoItemDto, TodoStatusDto, TokenUsageDto,
    WorkflowProgressDto,
};
// ExecutorEvent carries the EventBus payload within the host. Only the ACP
// mapper serializes it into v2 updates and negotiated Peri notifications.
pub use peri_acp_types::event_v2::{
    observe_event_to_executor, render_event_to_executor, state_event_to_executor,
};

use serde::{Deserialize, Serialize};

pub use event_mapping::AcpEvent;

#[cfg(test)]
mod variant_coverage_test;

#[path = "acp_event.rs"]
mod acp_event;
use acp_event as event_mapping;
