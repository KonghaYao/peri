//! Peri's built-in project Board. Protocol clients receive scoped views and
//! opaque receipts. The embedded SDK and claim proofs never leave this crate.
mod domain;
mod factory;
mod input;
mod schema;
mod server;
mod storage;

pub use domain::{actors_conflict, is_read_only_kind};
pub use input::BoardInstanceInput;
pub use server::{BoardMcpServer, CHANGES_URI};
