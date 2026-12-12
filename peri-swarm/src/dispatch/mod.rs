//! 会话寻址只依赖命令端口。调度器负责选择执行者和保活，不定义会话业务。
//! 定时触发由独立的 Automation 调度器负责。

pub mod local;
mod port;
pub use port::{SessionCommands, SessionOverlay};

#[cfg(feature = "rivet")]
pub mod cluster;
#[cfg(any(feature = "rivet", test))]
pub(crate) mod wire;
