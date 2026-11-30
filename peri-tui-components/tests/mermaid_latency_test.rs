//! 首帧延迟门槛与验收数字：release 构建下三类图各采样 30 次，P95 ≤ 150ms。
//!
//! 计时范围是 `PreviewEngine::observe` → `take_due` → `render_inline/final` →
//! `complete`，不包含 80ms 合流（首帧 due=now）。默认引擎是 mermaid-text；
//! 本文件的 limu 数字用**显式策略**（[`limu_policy`]），不依赖宿主环境变量。
//!
//! 默认 ignored，显式运行：
//!
//! ```text
//! cargo test -p peri-tui-components --release --test mermaid_latency_test -- --ignored --nocapture
//! ```

use std::time::{Duration, Instant};

use peri_tui_components::h_viewport::content_width;
use peri_tui_components::mermaid::engine::{self, EnginePolicy, RenderEngine};
use peri_tui_components::mermaid::fence::{
    FenceClose, FenceKind, MermaidFence, MermaidFenceKey, MermaidMessageIdentity, MermaidMessageRef,
};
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

/// 首批三类显式选择 limu；默认策略保持 mermaid-text。
fn limu_policy() -> EnginePolicy {
    EnginePolicy::defaults()
        .with_override(DiagramMode::Flowchart, RenderEngine::Limu)
        .with_override(DiagramMode::Sequence, RenderEngine::Limu)
        .with_override(DiagramMode::Block, RenderEngine::Limu)
}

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
fn first_frame(source: &str, closed: bool, name: &str, sample: usize) -> Duration {
    let fence = fence(source, closed);
    let now = Instant::now();
    let mut engine = PreviewEngine::with_policy(limu_policy());
    let started = Instant::now();
    let _view = engine.observe(key(name, sample), &fence, 80, false, now);
    let job = engine
        .take_due(now)
        .expect("the first drawable frame is due immediately");
    let result = match job.kind {
        JobKind::Preview => {
            engine::render_inline_with(job.engine, job.source.as_str(), job.mode, job.width)
        }
        JobKind::Final => {
            engine::render_final_with(job.engine, job.source.as_str(), job.mode, job.width)
        }
    };
    // 失败样本不得进入 P95：先断言成功，再把它计入样本。
    let output = result.unwrap_or_else(|error| panic!("{name} 首帧渲染失败: {error}"));
    engine.complete(job, Ok(output), Instant::now());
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
        println!("limu {name}: p50={p50:?} p95={p95:?} max={max:?} (n={SAMPLES})");
        assert!(p95 <= BUDGET, "{name} 首帧 P95 {p95:?} 超过 {BUDGET:?}");
    }
}

/// 验收 d：dense 全图的耗时与输出字节（记录用，不作门槛）。
#[test]
#[ignore = "diagnostic report; run with --release -- --ignored --nocapture"]
fn dense_full_render_report() {
    let started = Instant::now();
    let output = limu_policy()
        .render_full(DENSE, DiagramMode::Flowchart, 120)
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
    let policy = limu_policy();
    for width in [24usize, 32, 40, 80, 120] {
        for (name, source, mode) in [
            ("flowchart", FLOWCHART, DiagramMode::Flowchart),
            ("sequence", SEQUENCE, DiagramMode::Sequence),
            ("block", BLOCK, DiagramMode::Block),
        ] {
            let output = policy
                .render_inline(source, mode, width)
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

/// 父进程为隔离子进程设置的专用 marker：宿主环境即使带着引擎开关，
/// 直接 `--ignored` 也不会让子进程用例误跑。
const ROLLBACK_CHILD_MARKER: &str = "PERI_MERMAID_ROLLBACK_CHILD";

/// 进程级回退开关的端到端检查：环境变量在进程启动时只读一次，必须用隔离子进程验证。
/// 子进程不带按图型覆盖，避免「全局 mermaid-text + FLOWCHART=limu」这类合法组合干扰。
#[test]
#[ignore = "manual env-switch check; run with -- --ignored --nocapture"]
fn rollback_env_selects_the_requested_backend() {
    let exe = std::env::current_exe().expect("current test binary");
    for (value, expected) in [("mermaid-text", "mermaid-text"), ("limu", "limu")] {
        let status = std::process::Command::new(&exe)
            .args(["--exact", "rollback_env_child", "--ignored", "--nocapture"])
            .env(engine::ENGINE_ENV, value)
            .env(ROLLBACK_CHILD_MARKER, "1")
            .env_remove(engine::FLOWCHART_ENGINE_ENV)
            .env_remove(engine::SEQUENCE_ENGINE_ENV)
            .env_remove(engine::BLOCK_ENGINE_ENV)
            .status()
            .expect("spawn the isolated test process");
        assert!(
            status.success(),
            "{}={value} 的隔离子进程未能让三类选中 {expected}",
            engine::ENGINE_ENV
        );
        println!("{}={value} -> 三类均选中 {expected}", engine::ENGINE_ENV);
    }
}

/// 子进程用例：只读进程策略，断言三类都遵循全局开关。
#[test]
#[ignore = "child of rollback_env_selects_the_requested_backend"]
fn rollback_env_child() {
    // 没有父进程设置的 marker（直接 `--ignored` 或宿主环境变量）时跳过，避免误报。
    if std::env::var_os(ROLLBACK_CHILD_MARKER).is_none() {
        println!("{ROLLBACK_CHILD_MARKER} 未设置，跳过子进程检查");
        return;
    }
    let requested = std::env::var(engine::ENGINE_ENV).expect("父进程必须设置引擎开关");
    let expected = match requested.as_str() {
        "mermaid-text" => RenderEngine::MermaidText,
        "limu" => RenderEngine::Limu,
        other => panic!("unexpected engine value: {other}"),
    };
    for mode in [
        DiagramMode::Flowchart,
        DiagramMode::Sequence,
        DiagramMode::Block,
    ] {
        assert_eq!(
            engine::engine_for(mode),
            expected,
            "{mode:?} 未遵循 {}=requested",
            engine::ENGINE_ENV
        );
    }
}

/// 验收 a/c/d 的可见数字：block 帧、各列宽帧宽、概览/全图行数与历史一致性。
#[test]
#[ignore = "acceptance dump; run with --release -- --ignored --nocapture"]
fn acceptance_report() {
    let limu = limu_policy();

    let block = limu
        .render_full(BLOCK, DiagramMode::Block, 80)
        .expect("block full");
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
            let output = limu
                .render_inline(source, mode, width)
                .expect("inline render");
            println!(
                "{name} inline @{width}: {} lines, frame_width={}",
                output.lines().len(),
                content_width(output.lines())
            );
        }
    }

    let inline = limu
        .render_inline(DENSE, DiagramMode::Flowchart, 120)
        .expect("dense inline");
    let full = limu
        .render_full(DENSE, DiagramMode::Flowchart, 120)
        .expect("dense full");
    println!(
        "dense @120: inline {} lines / full {} lines / full {} bytes",
        inline.lines().len(),
        full.lines().len(),
        full.lines().iter().map(String::len).sum::<usize>()
    );

    let replay = rebuild_history(limu, &fence(BLOCK, true), 80, None);
    let same = match replay.content {
        PreviewContent::Frame {
            lines,
            layout_width,
            frame_width,
            engine: selected,
            ..
        } => {
            let expected = limu
                .render_final(BLOCK, DiagramMode::Block, 80)
                .expect("final");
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
