//! Gateway-side [`crate::service::SessionCommands`] backed by Rivet actors (S5).
//!
//! The gateway never owns session state: it locates the actor by
//! `["agent", logicalId]`, forwards typed actions through the Rivet client, and
//! re-emits the actor's event stream as the public SSE feed. The session row's
//! `rootSessionId` is decided inside the actor, never on the routing path.
//! Requests are never served from process memory.

mod rivet_service;

pub use rivet_service::{RivetDispatch, RivetServiceConfig, RivetSwarmService};
