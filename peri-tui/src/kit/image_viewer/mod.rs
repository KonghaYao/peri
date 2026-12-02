//! 图片缩放查看器（阶段 3a：核心层）。
//!
//! 目标行为（spec `2026-12-02-p1-tui-image-viewer` §2）：
//! - 打开时等比适应画布，初始比例 ≤ 100%；滚轮以指针为锚 ×1.2 / ÷1.2，
//!   范围 `[适应尺寸, 原图 400%]`；放大后拖拽/方向键平移并钳制四角；
//! - 只持有一个解码图；解码/编码各一个执行中任务 + 一个合并后的最新请求；
//! - 完成事件带版本戳，会话/图源/查看器代次/变换/字体/协议变化都会使旧结果
//!   （含失败回写）失效；
//! - 关闭返回阅读锚点/跟随模式/输入焦点，接线层负责应用。
//!
//! 接线在 [`crate::kit::image_viewer_host`]：`app_shell` 挂载唯一实例，消息区/
//! 输入区完成帧命中与键盘焦点动作写入全局请求槽，前景接管与清理门也在那里。
//!
//! 全局请求队列假设同一时刻只有一个查看器；接线层只挂载一个本地状态。
//! 版本门与清理计划都在状态层，渲染层只读。
//!
//! 分层：
//! - [`geometry`]：纯几何（fit/zoom/anchor/clamp/可见源窗口）；
//! - [`model`]：来源身份、版本门、恢复目标与降级/清理状态；
//! - [`state`]：查看器状态机与版本门；
//! - [`request`]：单 in-flight + 最新合并的后台解码/编码；
//! - [`layout`]：OverlayFrame 布局与稳定命中身份；
//! - [`render`]：buffer 绘制。

pub(crate) mod geometry;
pub(crate) mod layout;
pub(crate) mod model;
pub(crate) mod render;
pub(crate) mod request;
pub(crate) mod state;

pub(crate) use model::{
    ReadingAnchorKey, RestoreTarget, ViewerCleanup, ViewerFollow, ViewerSourceId,
};
pub(crate) use state::ViewerKey;
