//! Rivet 的传输与放置适配器。客户端和执行者共享路由键、错误及事件编码。

pub mod actor;
mod client;
pub use client::{RivetDispatch, RivetServiceConfig, RivetSwarmService};

use crate::domain::{ActorKey, LogicalId};

/// An actor's observation of durable progress at registration. Private to the
/// actor transport. This value MUST NOT advance a client's delivered cursor.
const TAIL_HEADER: &str = "x-peri-swarm-last-item-seq";

pub(crate) fn actor_key(id: &LogicalId) -> Vec<String> {
    ActorKey::new(id.clone())
        .segments()
        .iter()
        .map(|part| (*part).to_owned())
        .collect()
}
