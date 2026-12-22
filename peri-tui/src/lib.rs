//! TUI interface for Rust Agent - interactive terminal playground

#![allow(
    clippy::if_same_then_else,
    clippy::needless_range_loop,
    clippy::reversed_empty_ranges,
    clippy::let_underscore_future,
    clippy::question_mark,
    clippy::collapsible_else_if,
    clippy::ptr_arg,
    clippy::infallible_try_from
)]

pub mod acp_client;
pub mod alloc_config;
pub mod app;
pub(crate) mod application;
pub mod chatgpt_auth;
pub mod components;
pub mod config;
pub mod i18n;
pub mod kit;
pub mod launch;
pub mod mcp_cli;
pub mod thread;
pub mod truncate;
pub mod update;

#[cfg(test)]
mod terminal_acceptance_test;
#[cfg(test)]
mod terminal_quest_test;
