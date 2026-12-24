//! 对照原始流图的语义概览与 limu 完整布局，核对样图里的节点、边和分组。
//! 折叠分组会改变场景里的可见元素，这里只使用未折叠的样图。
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

/// 概览计数来自布局前的语义模型。
fn overview_counts(source: &str) -> (usize, usize, usize) {
    let overview = overview::build_unchecked(source)
        .unwrap_or_else(|error| panic!("flowchart overview: {}", error.reason()));
    (
        overview.node_count,
        overview.edge_count,
        overview.groups.len(),
    )
}

/// limu `Scene`：节点、边、分组按条目种类计数。
fn scene_counts(source: &str) -> (usize, usize, usize) {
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
#[ignore = "overview and scene counts; run with --release --test overview_parity_test -- --ignored --nocapture"]
fn flowchart_structure_counts_match_between_overview_and_scene() {
    for (name, source) in SAMPLES {
        let counts = overview_counts(source);
        let scene = scene_counts(source);
        println!("{name}: overview={counts:?} scene={scene:?}");
        assert_eq!(
            counts, scene,
            "{name} 的概览与完整布局结构计数不一致（节点 / 边 / 分组）"
        );
    }
}
