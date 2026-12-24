//! Mermaid 源确认、排版、语义概览与流式预览状态机。
//!
//! 调用方持有围栏扫描、消息调度、主题与 i18n。stream 只提交可信前缀，engine
//! 统一使用 limu 的解析结果生成概览与字符图。preview 管理调度与预览帧预算，
//! layout 缓存闭合终稿和详情全图。

pub mod engine;
pub mod fence;
pub mod frame;
pub mod layout;
pub mod limu_backend;
pub mod overview;
pub mod preview;
pub mod stream;

pub use fence::{
    FenceClose, FenceKind, MermaidFence, MermaidFenceKey, MermaidMessageIdentity,
    MermaidMessageRef, is_mermaid_info,
};
