//! 引擎分派：UI 与预览状态机唯一的渲染入口。
//!
//! 两个后端保持纯函数、互不调用：
//! - mermaid-text（[`super::frame`]）：flowchart 语义概览与显式回退的来源；
//! - limu（[`super::limu_backend`]）：limu-ascii 0.2.2 可画的全部 33 类，默认参与绘制。
//!
//! 选择规则只在 [`EnginePolicy`] 一处实现。**默认表按图型分流**：全部 33 类走 limu，
//! `Unknown`/`SourceOnly` 保持 mermaid-text。`PERI_MERMAID_ENGINE` 与按图型覆盖变量
//! 可在进程启动时整体回退；limu 未编译的图型即使被覆盖也按 mermaid-text 处理，
//! 避免在 parse 阶段报 `unsupported-diagram`。
//!
//! `block`、radar/treeView 与 13 类 limu-only 图型没有等价的 mermaid-text 渲染器：
//! block 的嵌套分组还会被 mermaid-text 跳过，共享边框无法表达归属。它们只由 limu
//! 绘制；按图型回退 mermaid-text 时按未知图型处理（只展示源码、不画图、不报错）。

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::OnceLock;

use super::frame::{FailureKind, OverviewGate, RenderFailure, RenderOutput};
use super::limu_backend::{self, LimuErrorCode, LimuRenderError};
use super::stream::{DiagramMode, strip_frontmatter, validate_final};

/// 进程级环境变量：全局默认后端。
pub const ENGINE_ENV: &str = "PERI_MERMAID_ENGINE";
/// 按图型覆盖的变量名；值优先于全局变量，启动期只读一次。
pub const FLOWCHART_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_FLOWCHART";
pub const SEQUENCE_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_SEQUENCE";
pub const STATE_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_STATE";
pub const CLASS_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_CLASS";
pub const ER_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_ER";
pub const MINDMAP_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_MINDMAP";
pub const ARCHITECTURE_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_ARCHITECTURE";
pub const JOURNEY_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_JOURNEY";
pub const TIMELINE_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_TIMELINE";
pub const QUADRANT_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_QUADRANT";
pub const REQUIREMENT_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_REQUIREMENT";
pub const BLOCK_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_BLOCK";
pub const KANBAN_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_KANBAN";
pub const C4_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_C4";
pub const AGENTFLOW_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_AGENTFLOW";
pub const CYNEFIN_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_CYNEFIN";
pub const EVENTMODELING_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_EVENTMODELING";
pub const INFO_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_INFO";
pub const ISHIKAWA_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_ISHIKAWA";
pub const RAILROAD_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_RAILROAD";
pub const SWIMLANE_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_SWIMLANE";
pub const TREEMAP_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_TREEMAP";
pub const USECASE_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_USECASE";
pub const VENN_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_VENN";
pub const WARDLEY_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_WARDLEY";
pub const PIE_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_PIE";
pub const GANTT_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_GANTT";
pub const XYCHART_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_XYCHART";
pub const GITGRAPH_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_GITGRAPH";
pub const SANKEY_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_SANKEY";
pub const PACKET_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_PACKET";
pub const RADAR_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_RADAR";
pub const TREEVIEW_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_TREEVIEW";

/// 图型对应的按图型覆盖变量；未知类型没有开关。
#[must_use]
pub fn engine_env(mode: DiagramMode) -> Option<&'static str> {
    match mode {
        DiagramMode::Flowchart => Some(FLOWCHART_ENGINE_ENV),
        DiagramMode::Sequence => Some(SEQUENCE_ENGINE_ENV),
        DiagramMode::State => Some(STATE_ENGINE_ENV),
        DiagramMode::Class => Some(CLASS_ENGINE_ENV),
        DiagramMode::Er => Some(ER_ENGINE_ENV),
        DiagramMode::Mindmap => Some(MINDMAP_ENGINE_ENV),
        DiagramMode::Architecture => Some(ARCHITECTURE_ENGINE_ENV),
        DiagramMode::Journey => Some(JOURNEY_ENGINE_ENV),
        DiagramMode::Timeline => Some(TIMELINE_ENGINE_ENV),
        DiagramMode::Quadrant => Some(QUADRANT_ENGINE_ENV),
        DiagramMode::Requirement => Some(REQUIREMENT_ENGINE_ENV),
        DiagramMode::Block => Some(BLOCK_ENGINE_ENV),
        DiagramMode::Kanban => Some(KANBAN_ENGINE_ENV),
        DiagramMode::C4 => Some(C4_ENGINE_ENV),
        DiagramMode::AgentFlow => Some(AGENTFLOW_ENGINE_ENV),
        DiagramMode::Cynefin => Some(CYNEFIN_ENGINE_ENV),
        DiagramMode::EventModeling => Some(EVENTMODELING_ENGINE_ENV),
        DiagramMode::Info => Some(INFO_ENGINE_ENV),
        DiagramMode::Ishikawa => Some(ISHIKAWA_ENGINE_ENV),
        DiagramMode::Railroad => Some(RAILROAD_ENGINE_ENV),
        DiagramMode::Swimlane => Some(SWIMLANE_ENGINE_ENV),
        DiagramMode::Treemap => Some(TREEMAP_ENGINE_ENV),
        DiagramMode::UseCase => Some(USECASE_ENGINE_ENV),
        DiagramMode::Venn => Some(VENN_ENGINE_ENV),
        DiagramMode::Wardley => Some(WARDLEY_ENGINE_ENV),
        DiagramMode::Pie => Some(PIE_ENGINE_ENV),
        DiagramMode::Gantt => Some(GANTT_ENGINE_ENV),
        DiagramMode::XyChart => Some(XYCHART_ENGINE_ENV),
        DiagramMode::GitGraph => Some(GITGRAPH_ENGINE_ENV),
        DiagramMode::Sankey => Some(SANKEY_ENGINE_ENV),
        DiagramMode::Packet => Some(PACKET_ENGINE_ENV),
        DiagramMode::Radar => Some(RADAR_ENGINE_ENV),
        DiagramMode::TreeView => Some(TREEVIEW_ENGINE_ENV),
        DiagramMode::Unknown | DiagramMode::SourceOnly => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderEngine {
    MermaidText,
    Limu,
}

impl RenderEngine {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::MermaidText => "mermaid-text",
            Self::Limu => "limu",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "mermaid-text" | "mermaidtext" => Some(Self::MermaidText),
            "limu" => Some(Self::Limu),
            _ => None,
        }
    }
}

/// 默认表 + 全局覆盖 + 按图型覆盖。`Copy`，可在测试里构造后直接传给渲染函数。
///
/// 三层优先级：按图型覆盖 > 全局覆盖 > 默认表。默认表让 limu-ascii 可画的
/// 33 类走 limu，其余图型（Unknown/SourceOnly）保持 mermaid-text；环境变量可整体回退。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnginePolicy {
    defaults: [RenderEngine; DiagramMode::COUNT],
    global: Option<RenderEngine>,
    overrides: [Option<RenderEngine>; DiagramMode::COUNT],
}

impl Default for EnginePolicy {
    fn default() -> Self {
        Self::defaults()
    }
}

impl EnginePolicy {
    /// 生产默认表：limu-ascii 可画的 33 类走 limu，其余 mermaid-text。
    #[must_use]
    pub fn defaults() -> Self {
        let mut defaults = [RenderEngine::MermaidText; DiagramMode::COUNT];
        for mode in DiagramMode::ALL {
            if limu_backend::supported(mode) {
                defaults[mode.index()] = RenderEngine::Limu;
            }
        }
        Self {
            defaults,
            global: None,
            overrides: [None; DiagramMode::COUNT],
        }
    }

    /// 全 mermaid-text：测试基线、旧路径对照与显式回退使用。
    #[must_use]
    pub fn mermaid_text_only() -> Self {
        Self {
            defaults: [RenderEngine::MermaidText; DiagramMode::COUNT],
            global: None,
            overrides: [None; DiagramMode::COUNT],
        }
    }

    /// 启动期读取一次环境变量；空值与非法值都按未设置处理（非法值附加 `tracing::warn`）。
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_lookup(|key| {
            // 非 UTF-8 的变量值无法参与解析，按未设置处理，避免整份覆盖被静默丢弃。
            let value = std::env::var_os(key)?.into_string().ok()?;
            (!value.trim().is_empty()).then_some(value)
        })
    }

    /// 纯解析层：测试用闭包注入变量，生产由 [`Self::from_env`] 读取进程环境。
    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let mut policy = Self::defaults();
        policy.global = read_setting(&lookup, ENGINE_ENV);
        for mode in DiagramMode::ALL {
            if let Some(key) = engine_env(mode)
                && let Some(engine) = read_setting(&lookup, key)
            {
                policy.overrides[mode.index()] = Some(engine);
            }
        }
        policy
    }

    /// 解析后的后端。limu 未编译的图型始终退回 mermaid-text。
    #[must_use]
    pub fn engine_for(&self, mode: DiagramMode) -> RenderEngine {
        let engine = self.overrides[mode.index()]
            .or(self.global)
            .unwrap_or(self.defaults[mode.index()]);
        if engine == RenderEngine::Limu && !limu_backend::supported(mode) {
            return RenderEngine::MermaidText;
        }
        engine
    }

    /// 策略边界上的图型识别。
    ///
    /// `block`、radar/treeView 与 13 类 limu-only 图型只在选中 limu 时保留自身模式；
    /// 按图型回退 mermaid-text 时与 main 一致地落到 [`DiagramMode::SourceOnly`]：
    /// 消息区只展示源码，不排队、不报能力错误。判决只依赖策略与首行，可确定性测试。
    #[must_use]
    pub fn detect_mode(&self, source: &str, terminal: bool) -> DiagramMode {
        let mode = super::stream::detect_mode(source, terminal);
        if mode.limu_only() && self.engine_for(mode) != RenderEngine::Limu {
            return DiagramMode::SourceOnly;
        }
        mode
    }

    #[must_use]
    pub fn with_override(mut self, mode: DiagramMode, engine: RenderEngine) -> Self {
        self.overrides[mode.index()] = Some(engine);
        self
    }

    #[must_use]
    pub fn with_global_override(mut self, engine: RenderEngine) -> Self {
        self.global = Some(engine);
        self
    }

    /// 聊天内联渲染（流式预览与历史未闭合前缀共用）。
    pub fn render_inline(
        self,
        source: &str,
        mode: DiagramMode,
        width: usize,
    ) -> Result<RenderOutput, RenderFailure> {
        render_with(self.engine_for(mode), source, mode, width, Surface::Inline)
    }

    /// 闭合终稿：先按图型验收完整语义，再按内联口径排版。
    pub fn render_final(
        self,
        source: &str,
        mode: DiagramMode,
        width: usize,
    ) -> Result<RenderOutput, RenderFailure> {
        render_final_with(self.engine_for(mode), source, mode, width)
    }

    /// 详情面板全图：不经过概览裁剪。
    pub fn render_full(
        self,
        source: &str,
        mode: DiagramMode,
        width: usize,
    ) -> Result<RenderOutput, RenderFailure> {
        render_with(self.engine_for(mode), source, mode, width, Surface::Full)
    }
}

fn read_setting(lookup: &impl Fn(&str) -> Option<String>, key: &str) -> Option<RenderEngine> {
    let value = lookup(key)?;
    if value.trim().is_empty() {
        // 空值等价于未设置：部署脚本里 `VAR=` 不应触发告警。
        return None;
    }
    match RenderEngine::parse(&value) {
        Some(engine) => Some(engine),
        None => {
            tracing::warn!(
                target: "mermaid",
                variable = key,
                value = %value,
                "ignoring invalid Mermaid engine override"
            );
            None
        }
    }
}

/// 进程级策略快照。环境变量只在这里读取一次；`Copy`，可安全持有。
#[must_use]
pub fn policy() -> EnginePolicy {
    static POLICY: OnceLock<EnginePolicy> = OnceLock::new();
    *POLICY.get_or_init(EnginePolicy::from_env)
}

/// 当前图型应使用的后端。分派与缓存键都以它为准。
#[must_use]
pub fn engine_for(mode: DiagramMode) -> RenderEngine {
    policy().engine_for(mode)
}

/// 策略边界上的图型识别（进程策略）。
#[must_use]
pub fn detect_mode(source: &str, terminal: bool) -> DiagramMode {
    policy().detect_mode(source, terminal)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Surface {
    /// 聊天内联 / 历史重建：概览门控 + 行预算。
    Inline,
    /// 详情全图：不裁剪。
    Full,
}

/// 聊天内联渲染（进程策略）。
pub fn render_inline(
    source: &str,
    mode: DiagramMode,
    width: usize,
) -> Result<RenderOutput, RenderFailure> {
    policy().render_inline(source, mode, width)
}

/// 闭合终稿（进程策略）。
pub fn render_final(
    source: &str,
    mode: DiagramMode,
    width: usize,
) -> Result<RenderOutput, RenderFailure> {
    policy().render_final(source, mode, width)
}

/// 详情面板全图（进程策略）。
pub fn render_full(
    source: &str,
    mode: DiagramMode,
    width: usize,
) -> Result<RenderOutput, RenderFailure> {
    policy().render_full(source, mode, width)
}

/// 按显式后端做内联排版。
///
/// 后台任务用它在提交时选定的后端上执行，与进程策略后续变化解耦；测试也用它
/// 直接验证两个后端的输出与回退。
pub fn render_inline_with(
    engine: RenderEngine,
    source: &str,
    mode: DiagramMode,
    width: usize,
) -> Result<RenderOutput, RenderFailure> {
    render_with(engine, source, mode, width, Surface::Inline)
}

/// 按显式后端做闭合终稿验收与内联排版。
pub fn render_final_with(
    engine: RenderEngine,
    source: &str,
    mode: DiagramMode,
    width: usize,
) -> Result<RenderOutput, RenderFailure> {
    validate_final(source, mode).map_err(RenderFailure::new)?;
    render_with(engine, source, mode, width, Surface::Inline)
}

/// 按显式后端做详情全图排版。
pub fn render_full_with(
    engine: RenderEngine,
    source: &str,
    mode: DiagramMode,
    width: usize,
) -> Result<RenderOutput, RenderFailure> {
    render_with(engine, source, mode, width, Surface::Full)
}

fn render_with(
    engine: RenderEngine,
    source: &str,
    mode: DiagramMode,
    width: usize,
    surface: Surface,
) -> Result<RenderOutput, RenderFailure> {
    // 详情全图与聊天内联遵守同一组几何预算（A2/§4.3）：源码上限在解析前、
    // 输出上限在排版后。超限只回短 `Budget` 原因，不交给 UI 缓存。
    if surface == Surface::Full {
        enforce_full_source_budget(source.len())?;
    }
    let output = match engine {
        RenderEngine::MermaidText => render_mermaid_text(source, mode, width, surface),
        RenderEngine::Limu => render_limu(source, mode, width, surface),
    }?;
    if surface == Surface::Full {
        enforce_full_output_budget(super::layout::geometry_bytes(output.lines()))?;
    }
    Ok(output)
}

/// 详情全图源码上限：与预览调度使用同一个 `MAX_LAYOUT_SOURCE_BYTES`。
fn enforce_full_source_budget(bytes: usize) -> Result<(), RenderFailure> {
    if bytes > super::layout::MAX_LAYOUT_SOURCE_BYTES {
        return Err(RenderFailure::with_kind(
            FailureKind::Budget,
            "diagram source exceeds the layout budget",
        ));
    }
    Ok(())
}

/// 详情全图输出上限：与预览 `complete` 使用同一个 `MAX_LAYOUT_OUTPUT_BYTES`。
fn enforce_full_output_budget(bytes: usize) -> Result<(), RenderFailure> {
    if bytes > super::layout::MAX_LAYOUT_OUTPUT_BYTES {
        return Err(RenderFailure::with_kind(
            FailureKind::Budget,
            "rendered diagram exceeds the layout budget",
        ));
    }
    Ok(())
}

fn render_mermaid_text(
    source: &str,
    mode: DiagramMode,
    width: usize,
    surface: Surface,
) -> Result<RenderOutput, RenderFailure> {
    if mode.limu_only() {
        // block 与 13 类 limu-only 图型没有等价的 mermaid-text 渲染器。默认策略下
        // 它们在 `EnginePolicy::detect_mode` 就被降级为源码；这里防御显式调用。
        return Err(RenderFailure::with_kind(
            FailureKind::Unsupported,
            "this diagram type is drawn by the limu backend only",
        ));
    }
    match surface {
        Surface::Inline => super::frame::render_source(source, width),
        Surface::Full => super::frame::render_full(source, width),
    }
}

fn render_limu(
    source: &str,
    mode: DiagramMode,
    layout_width: usize,
    surface: Surface,
) -> Result<RenderOutput, RenderFailure> {
    // frontmatter 是图配置而不是可绘制语句；概览与 limu 解析共用去头后的规范源码，
    // 展示与复制仍由调用方使用原文。
    let source = strip_frontmatter(source);
    let gate = (surface == Surface::Inline).then(|| OverviewGate::new(source));
    if let Some(overview) = gate.as_ref().and_then(|gate| gate.preferred(layout_width)) {
        return Ok(overview);
    }
    let width = u16::try_from(layout_width).unwrap_or(u16::MAX);
    // limu 在畸形嵌套/极窄列上仍有 panic 面；渲染调用是唯一需要兜底的位置。
    // 预览线程只有一条，panic 必须记录并转成失败，否则整条渲染链停止。
    let rendered = match catch_unwind(AssertUnwindSafe(|| {
        limu_backend::render_limu(source, width)
    })) {
        Ok(result) => result.map_err(limu_failure),
        Err(payload) => {
            let reason = panic_reason(&*payload);
            tracing::error!(
                target: "mermaid",
                panic = %reason,
                mode = ?mode,
                "limu render panicked"
            );
            Err(RenderFailure::new(format!("limu 渲染异常：{reason}")))
        }
    };
    let rendered = match rendered {
        Ok(rendered) => rendered,
        Err(failure) => {
            // limu 对该图型报 Unsupported（如 detector 不识别的大小写变体）时，
            // 按策略回退 mermaid-text 一次；limu-only 图型没有 mermaid-text 后端。
            if failure.kind() == FailureKind::Unsupported && !mode.limu_only() {
                return render_mermaid_text(source, mode, layout_width, surface);
            }
            return Err(failure);
        }
    };
    let mut lines = limu_lines(&rendered);
    if let Some(overview) = gate
        .as_ref()
        .and_then(|gate| gate.tall(lines.len(), layout_width))
    {
        return Ok(overview);
    }
    // 非 flowchart 的 limu 图没有语义概览：超过消息区行预算时只保留前 20 行，
    // 总行数通过独立的 `Clipped` 元数据上报（消息区在帧底追加提示行，不替换
    // 已有行）；详情全图不受影响。
    let clipped = if surface == Surface::Inline
        && mode != DiagramMode::Flowchart
        && lines.len() > super::overview::OVERVIEW_ROW_BUDGET
    {
        let total = lines.len();
        lines.truncate(super::overview::OVERVIEW_ROW_BUDGET - 1);
        Some(total)
    } else {
        None
    };
    Ok(match clipped {
        Some(total) => RenderOutput::from_clipped_lines(Arc::new(lines), RenderEngine::Limu, total),
        None => RenderOutput::from_lines(Arc::new(lines), RenderEngine::Limu),
    })
}

pub(crate) fn limu_failure(error: LimuRenderError) -> RenderFailure {
    let kind = match &error {
        LimuRenderError::Unsupported { .. } => FailureKind::Unsupported,
        LimuRenderError::Budget { .. } => FailureKind::Budget,
        LimuRenderError::Empty => FailureKind::Empty,
        LimuRenderError::Source { code, .. } => match code {
            // parse 阶段识别不出图型（如 limu detector 大小写敏感、而 main 的
            // 首词匹配不敏感）仍属能力边界：交给分派层回退 mermaid-text，
            // 不能当成语法错误直接抛给用户。
            LimuErrorCode::Unsupported => FailureKind::Unsupported,
            LimuErrorCode::Limit => FailureKind::Budget,
            LimuErrorCode::Syntax | LimuErrorCode::Semantic => FailureKind::Syntax,
        },
    };
    RenderFailure::with_kind(kind, error.to_string())
}

fn limu_lines(rendered: &str) -> Vec<String> {
    rendered
        .trim_end_matches(['\n', '\r'])
        .lines()
        .map(str::to_string)
        .collect()
}

fn panic_reason(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-string panic payload".to_string())
}

/// 诊断用：当前后端名。
#[must_use]
pub fn engine_name(mode: DiagramMode) -> &'static str {
    engine_for(mode).label()
}

#[cfg(test)]
#[path = "engine_test.rs"]
mod tests;
