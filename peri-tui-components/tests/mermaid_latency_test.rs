//! 首帧延迟门槛与验收数字：release 构建下三类图各采样 30 次，P95 ≤ 150ms。
//!
//! 计时范围是 `PreviewEngine::observe` → `take_due` → `render_inline/final` →
//! `complete`，不包含 80ms 合流（首帧 due=now）。
//!
//! 默认 ignored，显式运行：
//!
//! ```text
//! cargo test -p peri-tui-components --release --test mermaid_latency_test -- --ignored --nocapture
//! ```

use std::time::{Duration, Instant};

use peri_tui_components::h_viewport::content_width;
use peri_tui_components::mermaid::engine;
use peri_tui_components::mermaid::fence::{
    FenceClose, FenceKind, MermaidFence, MermaidFenceKey, MermaidMessageIdentity, MermaidMessageRef,
};
use peri_tui_components::mermaid::overview::OVERVIEW_ROW_BUDGET;
use peri_tui_components::mermaid::preview::{
    JobKind, PreviewContent, PreviewEngine, rebuild_history,
};
use peri_tui_components::mermaid::stream::DiagramMode;

const FLOWCHART: &str = include_str!("../src/mermaid/testdata/flowchart.mmd");
const SEQUENCE: &str = include_str!("../src/mermaid/testdata/sequence.mmd");
const BLOCK: &str = include_str!("../src/mermaid/testdata/block_nested_anonymous.mmd");
const DENSE: &str = include_str!("../src/mermaid/testdata/dense.mmd");

const SAMPLES: usize = 30;
const BUDGET: Duration = Duration::from_millis(150);

fn fence(source: &str, closed: bool) -> MermaidFence {
    MermaidFence {
        kind: FenceKind::Backtick,
        marker_len: 3,
        language: "mermaid".to_string(),
        info: "mermaid".to_string(),
        open_start: 0,
        body_start: 10,
        body_end: 10 + source.len(),
        end: 10 + source.len() + if closed { 4 } else { 0 },
        close: if closed {
            FenceClose::Closed
        } else {
            FenceClose::Open
        },
        opener_confirmed: true,
        opening_line: "```mermaid".to_string(),
        raw: source.to_string(),
        source: source.to_string(),
    }
}

fn key(name: &str, sample: usize) -> MermaidFenceKey {
    MermaidFenceKey {
        message: MermaidMessageIdentity {
            session_id: "mermaid-latency".to_string(),
            message: MermaidMessageRef::Persistent(format!("{name}-{sample}")),
        },
        open_start: 0,
    }
}

/// 首帧耗时：渲染失败不算样本（先断言成功），成功渲染与 `complete` 都在计时区间内。
fn first_frame(
    source: &str,
    mode: DiagramMode,
    closed: bool,
    name: &str,
    sample: usize,
) -> Duration {
    let fence = fence(source, closed);
    let now = Instant::now();
    let mut engine = PreviewEngine::new();
    let started = Instant::now();
    let _view = engine.observe(key(name, sample), &fence, 80, false, now);
    let job = engine
        .take_due(now)
        .expect("the first drawable frame is due immediately");
    assert_eq!(job.mode, mode, "{name} 首帧图型不符");
    let result = match job.kind {
        JobKind::Preview => engine::render_inline(job.source.as_str(), job.mode, job.width),
        JobKind::Final => engine::render_final(job.source.as_str(), job.mode, job.width),
    };
    // 失败样本不得进入 P95：先断言成功，再把它计入样本。
    let output = result.unwrap_or_else(|error| panic!("{name} 首帧渲染失败: {error}"));
    assert!(!output.lines().is_empty(), "{name} 首帧为空");
    assert!(
        output.lines().len() <= OVERVIEW_ROW_BUDGET,
        "{name} 首帧超高"
    );
    assert!(engine.complete(job, Ok(output), Instant::now()));
    started.elapsed()
}

fn percentile(sorted: &[Duration], percent: usize) -> Duration {
    let rank = (sorted.len() * percent).div_ceil(100);
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

#[test]
#[ignore = "release-only latency gate; run with --release -- --ignored --nocapture"]
fn first_frame_p95_stays_under_150ms() {
    for (name, source, mode, closed) in [
        ("flowchart", FLOWCHART, DiagramMode::Flowchart, false),
        ("sequence", SEQUENCE, DiagramMode::Sequence, false),
        ("block", BLOCK, DiagramMode::Block, true),
    ] {
        let _ = first_frame(source, mode, closed, name, 0);
        let mut samples: Vec<Duration> = (0..SAMPLES)
            .map(|sample| first_frame(source, mode, closed, name, sample))
            .collect();
        samples.sort();
        let p50 = percentile(&samples, 50);
        let p95 = percentile(&samples, 95);
        let max = *samples.last().expect("samples are non-empty");
        println!("limu {name}: p50={p50:?} p95={p95:?} max={max:?} (n={SAMPLES})");
        assert!(p95 <= BUDGET, "{name} 首帧 P95 {p95:?} 超过 {BUDGET:?}");
    }
}

/// 全部 33 个图型各采样 30 次闭合终稿首帧，门槛同为 150ms。
#[test]
#[ignore = "release-only latency gate; run with --release -- --ignored --nocapture"]
fn every_default_limu_diagram_first_frame_p95_stays_under_150ms() {
    const TYPES: &[(&str, &str, DiagramMode)] = &[
        ("flowchart", FLOWCHART, DiagramMode::Flowchart),
        ("sequence", SEQUENCE, DiagramMode::Sequence),
        ("block", BLOCK, DiagramMode::Block),
        (
            "state",
            include_str!("../src/mermaid/testdata/state.mmd"),
            DiagramMode::State,
        ),
        (
            "class",
            include_str!("../src/mermaid/testdata/class.mmd"),
            DiagramMode::Class,
        ),
        (
            "er",
            include_str!("../src/mermaid/testdata/er.mmd"),
            DiagramMode::Er,
        ),
        (
            "mindmap",
            include_str!("../src/mermaid/testdata/mindmap.mmd"),
            DiagramMode::Mindmap,
        ),
        (
            "architecture",
            include_str!("../src/mermaid/testdata/architecture.mmd"),
            DiagramMode::Architecture,
        ),
        (
            "journey",
            include_str!("../src/mermaid/testdata/journey.mmd"),
            DiagramMode::Journey,
        ),
        (
            "timeline",
            include_str!("../src/mermaid/testdata/timeline.mmd"),
            DiagramMode::Timeline,
        ),
        (
            "quadrant",
            include_str!("../src/mermaid/testdata/quadrant.mmd"),
            DiagramMode::Quadrant,
        ),
        (
            "requirement",
            include_str!("../src/mermaid/testdata/requirement.mmd"),
            DiagramMode::Requirement,
        ),
        (
            "kanban",
            include_str!("../src/mermaid/testdata/kanban.mmd"),
            DiagramMode::Kanban,
        ),
        (
            "c4",
            include_str!("../src/mermaid/testdata/c4.mmd"),
            DiagramMode::C4,
        ),
        (
            "agentflow",
            include_str!("../src/mermaid/testdata/agentflow.mmd"),
            DiagramMode::AgentFlow,
        ),
        (
            "cynefin",
            include_str!("../src/mermaid/testdata/cynefin.mmd"),
            DiagramMode::Cynefin,
        ),
        (
            "eventmodeling",
            include_str!("../src/mermaid/testdata/eventmodeling.mmd"),
            DiagramMode::EventModeling,
        ),
        (
            "info",
            include_str!("../src/mermaid/testdata/info.mmd"),
            DiagramMode::Info,
        ),
        (
            "ishikawa",
            include_str!("../src/mermaid/testdata/ishikawa.mmd"),
            DiagramMode::Ishikawa,
        ),
        (
            "railroad",
            include_str!("../src/mermaid/testdata/railroad.mmd"),
            DiagramMode::Railroad,
        ),
        (
            "swimlane",
            include_str!("../src/mermaid/testdata/swimlane.mmd"),
            DiagramMode::Swimlane,
        ),
        (
            "treemap",
            include_str!("../src/mermaid/testdata/treemap.mmd"),
            DiagramMode::Treemap,
        ),
        (
            "usecase",
            include_str!("../src/mermaid/testdata/usecase.mmd"),
            DiagramMode::UseCase,
        ),
        (
            "venn",
            include_str!("../src/mermaid/testdata/venn.mmd"),
            DiagramMode::Venn,
        ),
        (
            "wardley",
            include_str!("../src/mermaid/testdata/wardley.mmd"),
            DiagramMode::Wardley,
        ),
        (
            "pie",
            include_str!("../src/mermaid/testdata/pie.mmd"),
            DiagramMode::Pie,
        ),
        (
            "gantt",
            include_str!("../src/mermaid/testdata/gantt.mmd"),
            DiagramMode::Gantt,
        ),
        (
            "xychart",
            include_str!("../src/mermaid/testdata/xychart.mmd"),
            DiagramMode::XyChart,
        ),
        (
            "gitgraph",
            include_str!("../src/mermaid/testdata/gitgraph.mmd"),
            DiagramMode::GitGraph,
        ),
        (
            "sankey",
            include_str!("../src/mermaid/testdata/sankey.mmd"),
            DiagramMode::Sankey,
        ),
        (
            "packet",
            include_str!("../src/mermaid/testdata/packet.mmd"),
            DiagramMode::Packet,
        ),
        (
            "radar",
            include_str!("../src/mermaid/testdata/radar.mmd"),
            DiagramMode::Radar,
        ),
        (
            "treeview",
            include_str!("../src/mermaid/testdata/treeview.mmd"),
            DiagramMode::TreeView,
        ),
    ];
    assert_eq!(TYPES.len(), 33, "limu-ascii 可画的 33 类逐类采样");
    for (name, source, mode) in TYPES {
        let _ = first_frame(source, *mode, true, name, 0);
        let mut samples: Vec<Duration> = (0..SAMPLES)
            .map(|sample| first_frame(source, *mode, true, name, sample))
            .collect();
        samples.sort();
        let p50 = percentile(&samples, 50);
        let p95 = percentile(&samples, 95);
        let max = *samples.last().expect("samples are non-empty");
        println!("limu {name}: p50={p50:?} p95={p95:?} max={max:?} (n={SAMPLES})");
        assert!(p95 <= BUDGET, "{name} 首帧 P95 {p95:?} 超过 {BUDGET:?}");
    }
}

/// 记录 dense 全图的耗时与输出字节。
#[test]
#[ignore = "diagnostic report; run with --release -- --ignored --nocapture"]
fn dense_full_render_report() {
    let started = Instant::now();
    let output = engine::render_full(DENSE, DiagramMode::Flowchart, 120)
        .expect("limu renders the dense flowchart");
    let elapsed = started.elapsed();
    let bytes: usize = output.lines().iter().map(String::len).sum();
    println!(
        "dense full @120 (limu): {elapsed:?}, {} lines, {} bytes",
        output.lines().len(),
        bytes
    );
}

/// 三种图在 24/32/40/80/120 列的 limu 实际输出尺寸；flowchart 必须保持 LR（超宽横滚）。
#[test]
#[ignore = "measurement dump; run with --release -- --ignored --nocapture"]
fn limu_width_table() {
    for width in [24usize, 32, 40, 80, 120] {
        for (name, source, mode) in [
            ("flowchart", FLOWCHART, DiagramMode::Flowchart),
            ("sequence", SEQUENCE, DiagramMode::Sequence),
            ("block", BLOCK, DiagramMode::Block),
        ] {
            let output = engine::render_inline(source, mode, width)
                .unwrap_or_else(|error| panic!("{name} @ {width}: {error}"));
            let frame_width = content_width(output.lines());
            println!(
                "{name} limu @{width}: {} lines, frame_width={frame_width}, overflow={}",
                output.lines().len(),
                frame_width.saturating_sub(width)
            );
            if name == "flowchart" {
                let text = output.lines().join("\n");
                assert!(
                    text.contains('▶') && text.contains('◀'),
                    "flowchart @{width} 必须保持 LR：\n{text}"
                );
                assert!(frame_width > width, "flowchart @{width} 应超宽交给横滚");
            }
        }
    }
}

/// 记录 block 和 dense 的渲染结果，并比较历史重建与终稿。
#[test]
#[ignore = "acceptance dump; run with --release -- --ignored --nocapture"]
fn acceptance_report() {
    let block = engine::render_full(BLOCK, DiagramMode::Block, 80).expect("block full");
    println!(
        "block full @80: {} lines, {} columns",
        block.lines().len(),
        content_width(block.lines())
    );
    for line in block.lines() {
        println!("{line}");
    }

    let inline = engine::render_inline(DENSE, DiagramMode::Flowchart, 120).expect("dense inline");
    let full = engine::render_full(DENSE, DiagramMode::Flowchart, 120).expect("dense full");
    println!(
        "dense @120: inline {} lines / full {} lines / full {} bytes",
        inline.lines().len(),
        full.lines().len(),
        full.lines().iter().map(String::len).sum::<usize>()
    );

    let replay = rebuild_history(&fence(BLOCK, true), 80, None);
    let same = match replay.content {
        PreviewContent::Frame {
            lines,
            layout_width,
            frame_width,
            ..
        } => {
            let expected = engine::render_final(BLOCK, DiagramMode::Block, 80).expect("final");
            let equal = lines.as_slice() == expected.lines();
            println!(
                "block history == one-shot: {equal} (layout_width={layout_width}, frame_width={frame_width})"
            );
            equal
        }
        PreviewContent::Source => false,
    };
    assert!(same, "历史重开必须与一次性终稿逐行相等");
}
