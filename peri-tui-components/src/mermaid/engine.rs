//! 引擎分派：UI 与预览状态机唯一的渲染入口。
//!
//! 两个后端保持纯函数、互不调用：
//! - mermaid-text（[`super::frame`]）：全图型字符图与语义概览的来源；
//! - limu（[`super::limu_backend`]）：首批 flowchart / sequence / block。
//!
//! 选择规则只在 [`EnginePolicy`] 一处实现。默认表在 PR2 把首批三类切到 limu，
//! 其余图型继续 mermaid-text；`PERI_MERMAID_ENGINE` 与按图型覆盖变量可在进程
//! 启动时一键回退。limu 未编译的图型即使被覆盖也按 mermaid-text 处理，避免
//! 在 parse 阶段报 `unsupported-diagram`。

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::OnceLock;

use super::frame::{FailureKind, OverviewGate, RenderFailure, RenderOutput};
use super::limu_backend::{self, LimuRenderError};
use super::stream::{DiagramMode, validate_final};

/// 进程级环境变量：全局默认后端。
pub const ENGINE_ENV: &str = "PERI_MERMAID_ENGINE";
/// 按图型覆盖的变量名。PR2 只暴露首批三类；PR3 逐类切换时再扩展。
pub const FLOWCHART_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_FLOWCHART";
pub const SEQUENCE_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_SEQUENCE";
pub const BLOCK_ENGINE_ENV: &str = "PERI_MERMAID_ENGINE_BLOCK";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderEngine {
    MermaidText,
    Limu,
}

impl RenderEngine {
    fn label(self) -> &'static str {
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
/// 三层优先级：按图型覆盖 > 全局覆盖 > PR2 默认表。全局变量因此能一键把首批
/// 三类退回 mermaid-text，而按图型变量仍可单独再覆盖。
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
    /// PR2 默认：flowchart / sequence / block 走 limu，其余 mermaid-text。
    #[must_use]
    pub fn defaults() -> Self {
        let mut policy = Self {
            defaults: [RenderEngine::MermaidText; DiagramMode::COUNT],
            global: None,
            overrides: [None; DiagramMode::COUNT],
        };
        for mode in [
            DiagramMode::Flowchart,
            DiagramMode::Sequence,
            DiagramMode::Block,
        ] {
            policy.defaults[mode.index()] = RenderEngine::Limu;
        }
        policy
    }

    /// 启动期读取一次环境变量；非法值 `tracing::warn` 后保持默认。
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// 纯解析层：测试用闭包注入变量，生产由 [`Self::from_env`] 读取进程环境。
    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let mut policy = Self::defaults();
        policy.global = read_setting(&lookup, ENGINE_ENV);
        for (mode, key) in [
            (DiagramMode::Flowchart, FLOWCHART_ENGINE_ENV),
            (DiagramMode::Sequence, SEQUENCE_ENGINE_ENV),
            (DiagramMode::Block, BLOCK_ENGINE_ENV),
        ] {
            if let Some(engine) = read_setting(&lookup, key) {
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
}

fn read_setting(lookup: &impl Fn(&str) -> Option<String>, key: &str) -> Option<RenderEngine> {
    let value = lookup(key)?;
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

/// 进程级策略。环境变量只在这里读取一次。
fn process_policy() -> &'static EnginePolicy {
    static POLICY: OnceLock<EnginePolicy> = OnceLock::new();
    POLICY.get_or_init(EnginePolicy::from_env)
}

/// 当前图型应使用的后端。分派与缓存键都以它为准。
#[must_use]
pub fn engine_for(mode: DiagramMode) -> RenderEngine {
    process_policy().engine_for(mode)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Surface {
    /// 聊天内联 / 历史重建：概览门控 + 行预算。
    Inline,
    /// 详情全图：不裁剪。
    Full,
}

/// 聊天内联渲染（流式预览与历史未闭合前缀共用）。
pub fn render_inline(
    source: &str,
    mode: DiagramMode,
    width: usize,
) -> Result<RenderOutput, RenderFailure> {
    render_with(engine_for(mode), source, mode, width, Surface::Inline)
}

/// 闭合终稿：先按图型验收完整语义，再按内联口径排版。
pub fn render_final(
    source: &str,
    mode: DiagramMode,
    width: usize,
) -> Result<RenderOutput, RenderFailure> {
    validate_final(source, mode).map_err(RenderFailure::new)?;
    render_with(engine_for(mode), source, mode, width, Surface::Inline)
}

/// 详情面板全图：不经过概览裁剪。
pub fn render_full(
    source: &str,
    mode: DiagramMode,
    width: usize,
) -> Result<RenderOutput, RenderFailure> {
    render_with(engine_for(mode), source, mode, width, Surface::Full)
}

/// 显式后端入口；只供单元测试验证两个后端的输出与回退，不参与 UI 分派。
fn render_with(
    engine: RenderEngine,
    source: &str,
    mode: DiagramMode,
    width: usize,
    surface: Surface,
) -> Result<RenderOutput, RenderFailure> {
    match engine {
        RenderEngine::MermaidText => render_mermaid_text(source, mode, width, surface),
        RenderEngine::Limu => render_limu(source, mode, width, surface),
    }
}

fn render_mermaid_text(
    source: &str,
    mode: DiagramMode,
    width: usize,
    surface: Surface,
) -> Result<RenderOutput, RenderFailure> {
    if mode == DiagramMode::Block {
        // block 的内联/全图只由 limu 提供：mermaid-text 会跳过嵌套，画出来会误导。
        return Err(RenderFailure::with_kind(
            FailureKind::Unsupported,
            "block 图需要 limu 后端",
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
    let gate = (surface == Surface::Inline).then(|| OverviewGate::new(source));
    if let Some(overview) = gate.as_ref().and_then(|gate| gate.preferred(layout_width)) {
        return Ok(overview);
    }
    let width = u16::try_from(layout_width).unwrap_or(u16::MAX);
    // limu 0.2.1 在畸形嵌套/极窄列上仍有 panic 面；渲染调用是唯一需要兜底的位置。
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
            // limu-ascii 拒绝某张它声称支持的图：按策略回退 mermaid-text 一次。
            // 回退是同步的，不存在重试循环；block 没有 mermaid-text 后端。
            if failure.kind() == FailureKind::Unsupported && mode != DiagramMode::Block {
                return render_mermaid_text(source, mode, layout_width, surface);
            }
            return Err(failure);
        }
    };
    let lines = limu_lines(&rendered);
    if let Some(overview) = gate
        .as_ref()
        .and_then(|gate| gate.tall(lines.len(), layout_width))
    {
        return Ok(overview);
    }
    Ok(RenderOutput::from_lines(Arc::new(lines)))
}

fn limu_failure(error: LimuRenderError) -> RenderFailure {
    let kind = match &error {
        LimuRenderError::Unsupported { .. } => FailureKind::Unsupported,
        LimuRenderError::Empty => FailureKind::Empty,
        LimuRenderError::Source { code, .. } => {
            if *code == "limit" {
                FailureKind::Budget
            } else {
                FailureKind::Syntax
            }
        }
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
