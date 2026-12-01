//! 设计 §6 A4：flowchart 的语义结构在两个后端之间保持一致。
//!
//! mermaid-text `Graph` 派生的概览计数（节点 / 边 / 分组）与 limu `Scene` 的
//! 条目计数逐项对照。只覆盖 flowchart：非 flowchart 没有 mermaid-text 语义概览。
//!
//! 运行：
//!
//! ```text
//! cargo test -p peri-tui-components --release --test overview_parity_test -- --ignored --nocapture
//! ```

use limu::scene::Kind;
use peri_tui_components::mermaid::limu_backend::{self, LimuBudget};
use peri_tui_components::mermaid::{overview, stream::strip_frontmatter};

macro_rules! sample {
    ($name:literal) => {
        (
            $name,
            include_str!(concat!("../src/mermaid/testdata/", $name)),
        )
    };
}

const SAMPLES: &[(&str, &str)] = &[
    sample!("dense.mmd"),
    sample!("collaboration.mmd"),
    sample!("long_workflow.mmd"),
    sample!("flowchart.mmd"),
    sample!("flow_frontmatter.mmd"),
    sample!("flow_edge_label_semicolon.mmd"),
    sample!("flow_self_loop.mmd"),
    sample!("flow_back_edge.mmd"),
    sample!("flow_multi_edge.mmd"),
    sample!("flow_wide_lr.mmd"),
];

/// mermaid-text `Graph`：概览计数直接来自解析器结果。
fn mermaid_text_counts(source: &str) -> (usize, usize, usize) {
    let overview = overview::build_unchecked(source)
        .unwrap_or_else(|error| panic!("mermaid-text overview: {}", error.reason()));
    (
        overview.node_count,
        overview.edge_count,
        overview.groups.len(),
    )
}

/// limu `Scene`：节点、边、分组按条目种类计数。
fn limu_counts(source: &str) -> (usize, usize, usize) {
    let scene = limu_backend::layout_scene(strip_frontmatter(source), 80, LimuBudget::default())
        .expect("limu lays out the flowchart");
    let mut counts = (0, 0, 0);
    for item in &scene.items {
        match item.kind {
            Kind::Node => counts.0 += 1,
            Kind::Edge(_) => counts.1 += 1,
            Kind::Group => counts.2 += 1,
            Kind::Text | Kind::Mark => {}
        }
    }
    counts
}

#[test]
#[ignore = "A4 parity oracle; run with --release --test overview_parity_test -- --ignored --nocapture"]
fn flowchart_structure_counts_match_between_backends() {
    for (name, source) in SAMPLES {
        let text = mermaid_text_counts(source);
        let limu = limu_counts(source);
        println!("{name}: mermaid-text={text:?} limu={limu:?}");
        assert_eq!(
            text, limu,
            "{name} 的两个后端结构计数不一致（节点 / 边 / 分组）"
        );
    }
}
