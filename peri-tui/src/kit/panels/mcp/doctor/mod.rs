//! MCP Doctor 页签：诊断树、过滤、重新检查、跳回实例。

mod handler;
mod render;
mod run;
mod state;

pub(crate) use handler::handle_doctor_event;
pub(crate) use render::{build_table, render_doctor};
pub(crate) use run::dispatch_recheck;
pub(crate) use state::DoctorState;
