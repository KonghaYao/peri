//! limu 后端的 Storybook 对照页：首批三类与小图/大图/长时序。
//!
//! 主 Mermaid story 显式走 mermaid-text（旧路径对照）；这里把同一批样图交给
//! 引擎的内联入口 [`engine::render_inline_with`] 并**显式指定 limu 后端**：
//! 与消息区同一份概览门控与 21 行裁剪口径，长图会带「已截断」提示，且不受
//! 进程级 `PERI_MERMAID_ENGINE*` 回退影响。排版失败时退回源码并附一行原因，
//! 和 Mermaid story 的失败展示一致。

use peri_tui_components::mermaid::engine::{self, RenderEngine};
use peri_tui_components::mermaid::stream;
use ratatui::text::{Line, Span};

use super::document::DocumentContent;
use super::{StoryState, accent_style, muted_style, normal_style};

const FLOWCHART: &str = include_str!("../../../mermaid/testdata/flowchart.mmd");
const SEQUENCE: &str = include_str!("../../../mermaid/testdata/sequence.mmd");
const BLOCK: &str = include_str!("../../../mermaid/testdata/block_nested_anonymous.mmd");
const DENSE: &str = include_str!("../../../mermaid/testdata/dense.mmd");
const LONG_WORKFLOW: &str = include_str!("../../../mermaid/testdata/long_workflow.mmd");
const SEQUENCE_LONG: &str = include_str!("../../../mermaid/testdata/sequence_long.mmd");

fn limu_story(source: &'static str) -> StoryState {
    StoryState::Document {
        content: DocumentContent::MermaidLimu { source },
        scroll: 0,
        h_scroll: 0,
        pressed_button: None,
        h_drag: None,
        layout: None,
    }
}

fn flowchart_initial() -> StoryState {
    limu_story(FLOWCHART)
}

fn sequence_initial() -> StoryState {
    limu_story(SEQUENCE)
}

fn block_initial() -> StoryState {
    limu_story(BLOCK)
}

fn dense_initial() -> StoryState {
    limu_story(DENSE)
}

fn long_workflow_initial() -> StoryState {
    limu_story(LONG_WORKFLOW)
}

fn sequence_long_initial() -> StoryState {
    limu_story(SEQUENCE_LONG)
}

pub(super) const VARIANTS: &[super::Variant] = &[
    super::Variant {
        key: "flowchart",
        note: "limu：子图、判定分支与 Yes/No 边标签。",
        initial: flowchart_initial,
    },
    super::Variant {
        key: "sequence",
        note: "limu：参与者、autonumber、activate 与 alt 分支。",
        initial: sequence_initial,
    },
    super::Variant {
        key: "block",
        note: "limu：嵌套 block 分组与跨组边（共享边框，嵌套归属为已知限制）。",
        initial: block_initial,
    },
    super::Variant {
        key: "dense",
        note: "limu：144 节点 / 175 边 / 12 组；内联走语义概览（详情全图按 f）。",
        initial: dense_initial,
    },
    super::Variant {
        key: "long-workflow",
        note: "limu：72 节点长链；flowchart 内联走概览摘要，不进入裁剪。",
        initial: long_workflow_initial,
    },
    super::Variant {
        key: "sequence-long",
        note: "limu：长时序图，超过 21 行时保留前 20 行并显示「已截断」。",
        initial: sequence_long_initial,
    },
];

/// 文档行：显式 limu 后端 + 消息区同一内联口径（概览门控 + 非 flowchart 的 21 行裁剪）。
pub(super) fn lines(source: &str, width: usize) -> Vec<Line<'static>> {
    // 用无策略的 `stream::detect_mode`：对照组始终测 limu，不跟随进程 env 回退。
    let mode = stream::detect_mode(source, true);
    match engine::render_inline_with(RenderEngine::Limu, source, mode, width) {
        Ok(output) => {
            let mut rows: Vec<Line<'static>> = output
                .lines()
                .iter()
                .map(|row| Line::styled(row.clone(), normal_style()))
                .collect();
            if let Some(total) = output.clipped() {
                rows.push(Line::from(Span::styled(
                    format!("已截断：共 {total} 行"),
                    accent_style(),
                )));
            }
            rows
        }
        Err(error) => {
            let mut rows: Vec<Line<'static>> = source
                .lines()
                .map(|row| Line::styled(row.to_owned(), muted_style()))
                .collect();
            rows.push(Line::from(Span::styled(
                format!("limu: {error}"),
                accent_style(),
            )));
            rows
        }
    }
}
