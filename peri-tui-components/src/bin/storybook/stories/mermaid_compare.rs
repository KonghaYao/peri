//! limu 后端的 Storybook 对照页：首批三类与小图/大图/长时序。
//!
//! 主 Mermaid story 显式走 mermaid-text（旧路径对照）；这里把同一批样图交给
//! [`render_limu`] 排版，用来目视核对端点、箭头方向、标签归属、概览裁剪与组边界。
//! 排版失败时退回源码并附一行原因，和 Mermaid story 的失败展示一致。

use peri_tui_components::mermaid::limu_backend::render_limu;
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
        note: "limu：144 节点 / 175 边 / 12 组，核对大图标签与分组边界。",
        initial: dense_initial,
    },
    super::Variant {
        key: "long-workflow",
        note: "limu：72 节点长链，核对窄列下的全图与裁剪提示。",
        initial: long_workflow_initial,
    },
    super::Variant {
        key: "sequence-long",
        note: "limu：长时序图，核对超过 21 行时的裁剪提示保留前 20 行。",
        initial: sequence_long_initial,
    },
];

/// 文档行：limu 帧保持渲染器原始宽度，超宽由底部横向滚动条查看。
pub(super) fn lines(source: &str, width: usize) -> Vec<Line<'static>> {
    let width = u16::try_from(width).unwrap_or(u16::MAX);
    match render_limu(source, width) {
        Ok(frame) => frame
            .lines()
            .map(|row| Line::styled(row.to_owned(), normal_style()))
            .collect(),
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
