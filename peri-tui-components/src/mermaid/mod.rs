//! Mermaid 源确认、排版、语义概览与流式预览状态机。
//!
//! 只接收已确认的源码前缀与闭合状态；围栏扫描、消息调度、主题与 i18n 由调用方
//! 持有。`stream/` 只确认完整语句并给出规范化源码（去 frontmatter），`frame.rs`
//! 负责 mermaid-text 字符图布局，`limu_backend.rs` 负责 limu 字符图，`engine.rs`
//! 是唯一的后端分派点（默认全部 mermaid-text），`overview.rs` 派生大图摘要，
//! `preview.rs` 维护可信前缀与节流状态，`layout.rs` 共享几何缓存。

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
