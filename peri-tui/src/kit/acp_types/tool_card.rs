use super::current_turn::CurrentTurn;
use crate::kit::tool_semantics::TodoSnapshot;
use crate::kit::tui_render_unit::EntryStatus;
use crate::kit::tui_render_unit::FoldTarget;
use crate::kit::tui_render_unit::TuiRenderUnit;
use crate::kit::tui_render_unit::TuiToolCard;
use crate::kit::tui_render_unit::TuiToolPresentation;

use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static NEXT_SUBAGENT_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
#[path = "tool_card_test.rs"]
mod tests;

/// 从 `ToolCardAccumulator` 派生 `TuiToolCard`。
///
/// fold 按折叠策略取当前状态的目标值（所有状态均 Collapsed——正文之间只占一行）；
/// 工具只有在所属 turn 仍 active 且尚无输出时才是 running，
/// 避免 turn 取消后缺失 `ToolEnded` 导致卡片永久显示 spinner。hash 由
/// [`TuiToolCard::recompute_hash`] 单点计算（含 fold + user_modified，duration
/// 按秒取整避免每毫秒 hash 抖动）。
pub(crate) fn build_tool_card(t: &ToolCardAccumulator, turn_active: bool) -> TuiToolCard {
    let is_running = turn_active && t.output_summary.is_none();
    let running_duration_ms =
        is_running.then(|| peri_time::elapsed_since(t.started_at).as_millis() as u64);
    let status = if is_running {
        EntryStatus::Running
    } else if t.is_error {
        EntryStatus::Error
    } else {
        EntryStatus::Completed
    };
    let mut card = TuiToolCard {
        tool_id: t.tool_id.clone(),
        tool_name: t.tool_name.clone(),
        input_summary: t.input_summary.clone(),
        output_summary: t.output_summary.clone().unwrap_or_default(),
        is_error: t.is_error,
        is_running,
        running_duration_ms,
        // [G-started_at] completed 时长在 end_tool 时冻结（同源 started_at），
        // 与 running 时长同一口径；hash 按秒取整（recompute_hash）。
        completed_duration_ms: if is_running {
            None
        } else {
            t.completed_duration_ms
        },
        // [G-Diff] Edit/Write 完成且非 error 时解析输出中的 unified diff——
        // 解析失败（非法/二进制/超限）静默降级到 diff_change_summary 兜底；
        // path_hint 取自原始输入的 file_path（Edit/Write 摘要口径）。
        diff: parse_tool_diff(
            &t.tool_name,
            t.output_summary.as_deref().unwrap_or(""),
            t.output_summary.is_none() || t.is_error,
            tool_path_hint(&t.tool_name, &t.raw_input),
        ),
        presentation: t.presentation.clone(),
        fold: crate::kit::tui_render_unit::fold_for_status(FoldTarget::Tool, status),
        user_modified: false,
        tool_calls_count: 0,
        images: t.images.clone(),
        images_omitted: t.images_omitted,
        content_hash: 0,
    };
    card.recompute_hash();
    card
}

/// [G-Diff] 从工具原始输入提取 path hint（Edit/Write 的 `file_path`）。
///
/// 按名门控先经 IF-D15 归一 helper（effective name → 原始名），未命中回落原样。
fn tool_path_hint(tool_name: &str, raw_input: &serde_json::Value) -> Option<String> {
    let name = peri_acp_types::builtin_mcp::original_tool_name_of_effective(tool_name)
        .unwrap_or(tool_name);
    if !matches!(name, "Edit" | "Write") {
        return None;
    }
    raw_input
        .get("file_path")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .filter(|p| !p.is_empty())
}

/// [G-Diff] 生产路径的 diff 解析入口：仅 Edit/Write 完成态（非 running、
/// 非 error）尝试解析；其余场景恒 `None`（数据不可达省略，G-Tokens 同口径）。
///
/// 按名门控先经 IF-D15 归一 helper（effective name → 原始名），未命中回落原样：
/// 未命中（未知 / 外部 `mcp__*`）仍恒 `None`，与迁移前逐位一致。
pub(crate) fn parse_tool_diff(
    tool_name: &str,
    output: &str,
    skip: bool,
    path_hint: Option<String>,
) -> Option<crate::kit::tui_render_unit::TuiDiffBlock> {
    let name = peri_acp_types::builtin_mcp::original_tool_name_of_effective(tool_name)
        .unwrap_or(tool_name);
    if skip || !matches!(name, "Edit" | "Write") {
        return None;
    }
    // [Slice 5] 两段式：优先 unified diff（协议未来携带 diff 文本时自动接管），
    // 失败后回退真实摘要文本（"Added 3 lines to P" 等——事件流中 Edit/Write
    // 输出即摘要，unified diff 数据不可达）。
    crate::kit::diff_parser::parse_unified_diff(output, path_hint.as_deref())
        .or_else(|| crate::kit::diff_parser::parse_edit_write_summary(output, path_hint.as_deref()))
}

/// In-progress tool card accumulator.
#[derive(Debug, Clone)]
pub struct ToolCardAccumulator {
    /// Tool call identifier (matches `tool_id` from the protocol).
    pub tool_id: String,
    /// Human-readable tool name (e.g. `"Edit"`, `"Bash"`).
    pub tool_name: String,
    /// Short summary of the tool's input arguments.
    pub input_summary: String,
    /// 原始结构化输入；仅供专属语义展示生成，绝不从输出推导。
    pub raw_input: Value,
    /// 专属工具卡片的用户语义展示；未知工具保持通用卡片。
    pub presentation: TuiToolPresentation,
    /// Short summary of the tool's output (filled by `"tool-ended"`).
    pub output_summary: Option<String>,
    /// Whether the tool returned an error.
    pub is_error: bool,
    /// When the tool started on the TUI side.
    pub started_at: Instant,
    /// Completed 时长（毫秒）——`end_tool` 时由 `started_at` 冻结一次，
    /// 之后不再增长（§6.4 完成行的 `37ms`/`4.2s`；G-started_at）。
    /// Running 中为 `None`。
    pub completed_duration_ms: Option<u64>,
    /// 是否已有 SubAgent segment 声明与此 ToolCard 关联。
    /// 防止多 Agent 场景下 SubAgent 段错配到错误的 ToolCard。
    pub claimed_by_subagent: bool,
    /// 工具结果携带的图片身份（载荷在上传仓库）。
    pub images: Vec<crate::kit::image_view::UploadId>,
    /// 展示预算省略的图片数（服务端只在 `_meta` 报告计数，载荷不在事件里）。
    pub images_omitted: u32,
}

impl ToolCardAccumulator {
    pub(crate) fn finish(
        &mut self,
        output: String,
        is_error: bool,
        retain_images: impl FnOnce() -> (Vec<crate::kit::image_view::UploadId>, u32),
    ) -> bool {
        if self.output_summary.is_some() {
            return false;
        }
        let (images, images_omitted) = retain_images();
        self.output_summary = Some(output);
        self.is_error = is_error;
        self.images = images;
        self.images_omitted = images_omitted;
        self.completed_duration_ms =
            Some(peri_time::elapsed_since(self.started_at).as_millis() as u64);
        true
    }

    pub(crate) fn upgrade_input(&mut self, tool: Self) -> bool {
        if tool.raw_input.is_null() || !self.raw_input.is_null() {
            return false;
        }
        self.tool_name = tool.tool_name;
        self.raw_input = tool.raw_input;
        self.input_summary = tool.input_summary;
        self.presentation = tool.presentation;
        true
    }

    /// Create a generic in-progress tool card from a replay or legacy event.
    #[must_use]
    pub fn new(tool_id: String, tool_name: String, input_summary: String) -> Self {
        Self::with_input(tool_id, tool_name, input_summary, Value::Null, None)
    }

    /// Create an in-progress card while retaining the structured input for semantic rendering.
    pub(crate) fn with_input(
        tool_id: String,
        tool_name: String,
        input_summary: String,
        raw_input: Value,
        previous_todos: Option<&TodoSnapshot>,
    ) -> Self {
        let presentation =
            crate::kit::tool_semantics::presentation_for(&tool_name, &raw_input, previous_todos);
        Self {
            tool_id,
            tool_name,
            input_summary,
            raw_input,
            presentation,
            output_summary: None,
            is_error: false,
            started_at: peri_time::monotonic_now(),
            completed_duration_ms: None,
            claimed_by_subagent: false,
            images: Vec::new(),
            images_omitted: 0,
        }
    }
}

/// In-progress sub-agent accumulator.
#[derive(Debug, Clone)]
pub struct SubAgentAccumulator {
    /// TUI-local identity for this occurrence; resumes retain agent_id but get a new instance.
    pub instance_id: String,
    pub agent_id: String,
    pub agent_name: String,
    pub execution: Option<peri_acp_types::session::ExecutionBinding>,
    pub preview_omitted: bool,
    /// 后台 subagent 的生命周期跨 turn，turn 边界只能冻结、不能保留活动容器。
    pub is_background: bool,
    pub is_running: bool,
    /// 已从父 turn 消费并交给归档入口，不再接受该轮次的事件路由。
    pub archived: bool,
    /// Parent 终态唯一事实源——由 `SubagentStopped.is_error` 写入；
    /// nested child tool error 不参与。
    pub is_error: bool,
    /// Genuine parent error 的可见原因（`SubagentStopped.result` 非空白时保存，
    /// 原始文本未 trim）。
    pub error_reason: Option<String>,
    pub child_turn: CurrentTurn,
    pub(super) projection: crate::kit::tui_render_unit::SubAgentProjection,
    /// Cached view_model result, invalidated on any mutation.
    pub(super) cached_view_model: std::cell::RefCell<Option<TuiRenderUnit>>,
}

impl SubAgentAccumulator {
    #[must_use]
    pub fn new(agent_id: String, agent_name: String) -> Self {
        let child_turn = CurrentTurn::new();
        Self {
            instance_id: format!(
                "subagent-{}",
                NEXT_SUBAGENT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed)
            ),
            agent_id,
            agent_name,
            execution: None,
            preview_omitted: false,
            is_background: false,
            is_running: true,
            archived: false,
            is_error: false,
            error_reason: None,
            child_turn,
            projection: Default::default(),
            cached_view_model: std::cell::RefCell::new(None),
        }
    }

    pub(super) fn append_text(&mut self, text: &str, message_id: Option<&str>) {
        if !self.is_running {
            return;
        }
        let text = self.admit_preview_text(text);
        self.child_turn.append_child_chunk(text, message_id, false);
        self.cached_view_model.replace(None);
        self.bound_preview();
    }

    pub(super) fn append_reasoning(&mut self, text: &str, message_id: Option<&str>) {
        if !self.is_running {
            return;
        }
        let text = self.admit_preview_text(text);
        self.child_turn.append_child_chunk(text, message_id, true);
        self.cached_view_model.replace(None);
        self.bound_preview();
    }

    pub(super) fn start_tool(&mut self, tool: ToolCardAccumulator) {
        if !self.is_running {
            return;
        }
        self.child_turn.start_tool(tool);
        if !self.is_running {
            self.child_turn.deactivate();
        }
        self.cached_view_model.replace(None);
        self.bound_preview();
    }

    pub(super) fn end_tool(
        &mut self,
        tool_id: &str,
        output: String,
        is_error: bool,
        retain_images: impl FnOnce() -> (Vec<crate::kit::image_view::UploadId>, u32),
    ) -> bool {
        if !self.is_running {
            return false;
        }
        let ended = self
            .child_turn
            .end_tool_with_images(tool_id, output, is_error, retain_images);
        if ended {
            self.cached_view_model.replace(None);
            self.bound_preview();
        }
        ended
    }

    pub(crate) fn view_model(&mut self) -> TuiRenderUnit {
        // 缓存命中——直接返回。子 turn 的 VM 缓存由 mutation 时 eager sync 维护，
        // 这里不再需要 child_turn.clone() + view_models() 全量重建。后台标记变化
        // 必须使缓存失效（渲染层据此选择静态/动画符号）。
        if let Some(vm) = self.cached_view_model.borrow().as_ref()
            && matches!(
                vm,
                TuiRenderUnit::TuiSubAgentGroup(group) if group.is_background == self.is_background
            )
        {
            return vm.clone();
        }

        // 统一走 child_turn 的统一入口（走 cache_dirty 检查，dirty 时先 sync_cache）
        // 而非直读 cached_view_models 私有字段。当前生产路径 child_turn.cache_dirty
        // 恒为 false（mutation 全部 eager sync，invalidate_cache 只作用于顶层
        // current_turn），此时该入口是 O(1) 直读，与直接访问字段成本相同；一旦未来
        // 对 child_turn 增加 invalidate 调用（如子工具时长刷新），这里会自动重同步，
        // 不会静默渲染陈旧内容。
        let child_vms = self.child_turn.view_models();
        let status = if self.is_running {
            EntryStatus::Running
        } else if self.is_error {
            EntryStatus::Error
        } else {
            EntryStatus::Completed
        };
        let child_hash = self.projection.child_hash(None, child_vms);
        let group = crate::kit::tui_render_unit::TuiSubAgentGroup::with_child_hash(
            self.instance_id.clone(),
            self.agent_id.clone(),
            self.agent_name.clone(),
            child_vms.clone(),
            self.preview_omitted,
            status,
            self.is_background,
            self.error_reason.clone(),
            child_hash,
        );
        let vm = TuiRenderUnit::TuiSubAgentGroup(group);
        self.cached_view_model.replace(Some(vm.clone()));
        vm
    }
}
