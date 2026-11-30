//! 首帧延迟门槛：release 构建下三类图各采样 30 次，P95 ≤ 150ms。
//!
//! 计时范围是 `PreviewEngine::observe` → `take_due` → `render_inline/final` →
//! `complete`，不包含 80ms 合流（首帧 due=now）。默认 ignored，显式运行：
//!
//! ```text
//! cargo test -p peri-tui-components --release --test mermaid_latency_test -- --ignored --nocapture
//! ```

use std::time::{Duration, Instant};

use peri_tui_components::mermaid::engine;
use peri_tui_components::mermaid::fence::{
    FenceClose, FenceKind, MermaidFence, MermaidFenceKey, MermaidMessageIdentity, MermaidMessageRef,
};
use peri_tui_components::mermaid::preview::{JobKind, PreviewEngine};
use peri_tui_components::mermaid::stream::DiagramMode;

const FLOWCHART: &str = include_str!("../src/mermaid/testdata/flowchart.mmd");
const SEQUENCE: &str = include_str!("../src/mermaid/testdata/sequence.mmd");
const BLOCK: &str = include_str!("../src/mermaid/testdata/block_nested_anonymous.mmd");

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

fn first_frame(source: &str, closed: bool, name: &str, sample: usize) -> Duration {
    let fence = fence(source, closed);
    let now = Instant::now();
    let mut engine = PreviewEngine::new();
    let started = Instant::now();
    let _view = engine.observe(key(name, sample), &fence, 80, false, now);
    let job = engine
        .take_due(now)
        .expect("the first drawable frame is due immediately");
    let result = match job.kind {
        JobKind::Preview => engine::render_inline(job.source.as_str(), job.mode, job.width),
        JobKind::Final => engine::render_final(job.source.as_str(), job.mode, job.width),
    };
    engine.complete(job, result, Instant::now());
    started.elapsed()
}

fn percentile(sorted: &[Duration], percent: usize) -> Duration {
    let rank = (sorted.len() * percent).div_ceil(100);
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

#[test]
#[ignore = "release-only latency gate; run with --release -- --ignored --nocapture"]
fn first_frame_p95_stays_under_150ms() {
    for (name, source, closed) in [
        ("flowchart", FLOWCHART, false),
        ("sequence", SEQUENCE, false),
        ("block", BLOCK, true),
    ] {
        let _ = first_frame(source, closed, name, 0);
        let mut samples: Vec<Duration> = (0..SAMPLES)
            .map(|sample| first_frame(source, closed, name, sample))
            .collect();
        samples.sort();
        let p50 = percentile(&samples, 50);
        let p95 = percentile(&samples, 95);
        let max = *samples.last().expect("samples are non-empty");
        println!("{name}: p50={p50:?} p95={p95:?} max={max:?} (n={SAMPLES})");
        assert!(p95 <= BUDGET, "{name} 首帧 P95 {p95:?} 超过 {BUDGET:?}");
    }
}

/// 验收 d：dense 全图的耗时与输出字节（记录用，不作门槛）。
#[test]
#[ignore = "diagnostic report; run with --release -- --ignored --nocapture"]
fn dense_full_render_report() {
    const DENSE: &str = include_str!("../src/mermaid/testdata/dense.mmd");
    let started = Instant::now();
    let output = engine::render_full(DENSE, DiagramMode::Flowchart, 120)
        .expect("limu renders the dense flowchart");
    let elapsed = started.elapsed();
    let bytes: usize = output.lines().iter().map(String::len).sum();
    println!(
        "dense full @120: {elapsed:?}, {} lines, {} bytes",
        output.lines().len(),
        bytes
    );
}

/// 进程级回退开关的端到端检查：显式带 `PERI_MERMAID_ENGINE` 运行时校验三类选择。
#[test]
#[ignore = "manual env-switch check; run with PERI_MERMAID_ENGINE=... and -- --ignored --nocapture"]
fn rollback_env_selects_the_requested_backend() {
    let requested = std::env::var(engine::ENGINE_ENV).ok();
    let Some(requested) = requested else {
        return;
    };
    let expected = match requested.as_str() {
        "mermaid-text" => "mermaid-text",
        "limu" => "limu",
        _ => return,
    };
    for mode in [
        DiagramMode::Flowchart,
        DiagramMode::Sequence,
        DiagramMode::Block,
    ] {
        assert_eq!(
            engine::engine_name(mode),
            expected,
            "{mode:?} 未遵循 {}=requested",
            engine::ENGINE_ENV
        );
    }
    println!(
        "{}={requested} -> 三类均选中 {requested}",
        engine::ENGINE_ENV
    );
}

/// 验收 a/c/d 的可见数字：block 帧、各列宽帧宽、概览/全图行数与历史一致性。
#[test]
#[ignore = "acceptance dump; run with --release -- --ignored --nocapture"]
fn acceptance_report() {
    use peri_tui_components::h_viewport::content_width;
    use peri_tui_components::mermaid::preview::{PreviewContent, rebuild_history};

    let block = engine::render_full(BLOCK, DiagramMode::Block, 80).expect("block full");
    println!(
        "block full @80: {} lines, {} columns",
        block.lines().len(),
        content_width(block.lines())
    );
    for line in block.lines() {
        println!("{line}");
    }

    for width in [24, 32, 40, 80, 120] {
        for (name, source, mode) in [
            ("flowchart", FLOWCHART, DiagramMode::Flowchart),
            ("sequence", SEQUENCE, DiagramMode::Sequence),
            ("block", BLOCK, DiagramMode::Block),
        ] {
            let output = engine::render_inline(source, mode, width).expect("inline");
            println!(
                "{name} inline @{width}: {} lines, frame_width={}",
                output.lines().len(),
                content_width(output.lines())
            );
        }
    }

    const DENSE: &str = include_str!("../src/mermaid/testdata/dense.mmd");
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
            engine: selected,
            ..
        } => {
            let expected = engine::render_final(BLOCK, DiagramMode::Block, 80).expect("final");
            let equal = lines.as_slice() == expected.lines();
            println!(
                "block history == one-shot: {equal} (layout_width={layout_width}, frame_width={frame_width}, engine={selected:?})"
            );
            equal
        }
        PreviewContent::Source => false,
    };
    assert!(same, "历史重开必须与一次性终稿逐行相等");
}
