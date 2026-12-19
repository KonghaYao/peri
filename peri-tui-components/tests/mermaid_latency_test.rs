//! 首帧延迟门槛与验收数字：release 构建下三类图各采样 30 次，P95 ≤ 150ms。
//!
//! 计时范围是 `PreviewEngine::observe` → `take_due` → `render_inline/final` →
//! `complete`，不包含 80ms 合流（首帧 due=now）。三类图在默认策略下已走 limu；
//! 本文件仍用显式策略构造状态机，避免其它图型的默认值影响断言。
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

/// 生产默认：limu-ascii 能画的图型走 limu；本文件只测首批三类。
fn limu_policy() -> EnginePolicy {
    EnginePolicy::defaults()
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
///
/// 样本必须来自 limu；flowchart 的语义概览按设计由 mermaid-text `Graph` 派生，
/// 单独接受（但仍需受概览行预算约束），其余图型若落到 mermaid-text 视为测量错误。
fn first_frame(
    source: &str,
    mode: DiagramMode,
    closed: bool,
    name: &str,
    sample: usize,
) -> Duration {
    let fence = fence(source, closed);
    let now = Instant::now();
    let mut engine = PreviewEngine::with_policy(limu_policy());
    let started = Instant::now();
    let _view = engine.observe(key(name, sample), &fence, 80, false, now);
    let job = engine
        .take_due(now)
        .expect("the first drawable frame is due immediately");
    assert_eq!(
        job.engine,
        RenderEngine::Limu,
        "{name} 首帧任务必须派给 limu"
    );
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
    match (mode, output.engine()) {
        (_, RenderEngine::Limu) => {}
        (DiagramMode::Flowchart, RenderEngine::MermaidText) => {
            assert!(
                output.lines().len() <= OVERVIEW_ROW_BUDGET,
                "{name} 的 mermaid-text 帧只允许是受行预算约束的语义概览"
            );
        }
        (_, actual) => panic!("{name} 首帧实际由 {actual:?} 生产，不能计入 limu 延迟"),
    }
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

/// 全部 33 个默认 limu 图型各采样 30 次闭合终稿首帧；门槛同为 150ms。
///
/// 与 [`first_frame_p95_stays_under_150ms`] 的区别：这里逐类覆盖默认表，任何
/// 一类在状态机里退回 mermaid-text 或渲染失败都会暴露。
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
        assert_eq!(
            limu_policy().engine_for(*mode),
            RenderEngine::Limu,
            "{name} 默认后端不是 limu"
        );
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
/// 单个图型回退子进程要断言的图型下标（`DiagramMode::ALL`）。
const ROLLBACK_CHILD_INDEX: &str = "PERI_MERMAID_ROLLBACK_CHILD_INDEX";

fn isolated_child(
    exe: &std::path::Path,
    test: &str,
    env: &[(&str, &str)],
) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    command.args(["--exact", test, "--ignored", "--nocapture"]);
    for mode in DiagramMode::ALL {
        if let Some(key) = engine::engine_env(mode) {
            command.env_remove(key);
        }
    }
    command.env_remove(engine::ENGINE_ENV);
    command.env(ROLLBACK_CHILD_MARKER, "1");
    for (key, value) in env {
        command.env(key, value);
    }
    command
}

/// 进程级回退开关的端到端检查：环境变量在进程启动时只读一次，必须用隔离子进程验证。
/// 子进程不带按图型覆盖，避免「全局 mermaid-text + FLOWCHART=limu」这类合法组合干扰。
#[test]
#[ignore = "manual env-switch check; run with -- --ignored --nocapture"]
fn rollback_env_selects_the_requested_backend() {
    let exe = std::env::current_exe().expect("current test binary");
    for (value, expected) in [("mermaid-text", "mermaid-text"), ("limu", "limu")] {
        let status = isolated_child(&exe, "rollback_env_child", &[(engine::ENGINE_ENV, value)])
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

/// 33 个 limu 图型逐个回退：每个子进程只设置一个按图型变量，断言该类回退、
/// 另一个 limu 图型保持默认。
#[test]
#[ignore = "manual per-type env check; run with -- --ignored --nocapture"]
fn per_type_env_rollback_covers_every_limu_diagram() {
    use peri_tui_components::mermaid::limu_backend;

    let exe = std::env::current_exe().expect("current test binary");
    let mut checked = 0;
    for (index, mode) in DiagramMode::ALL.iter().enumerate() {
        if !limu_backend::supported(*mode) {
            continue;
        }
        let key = engine::engine_env(*mode).expect("limu 图型必须有按图型开关");
        let status = isolated_child(
            &exe,
            "per_type_env_child",
            &[
                (key, "mermaid-text"),
                (ROLLBACK_CHILD_INDEX, &index.to_string()),
            ],
        )
        .status()
        .expect("spawn the isolated test process");
        assert!(status.success(), "{key}=mermaid-text 的隔离子进程失败");
        println!("{key}=mermaid-text -> {mode:?} 回退成功");
        checked += 1;
    }
    assert_eq!(checked, 33, "33 类 limu 图型都要有按图型回退开关");
}

/// 子进程用例：只断言被点名的图型回退，另一个 limu 图型仍走默认。
#[test]
#[ignore = "child of per_type_env_rollback_covers_every_limu_diagram"]
fn per_type_env_child() {
    if std::env::var_os(ROLLBACK_CHILD_MARKER).is_none() {
        println!("{ROLLBACK_CHILD_MARKER} 未设置，跳过子进程检查");
        return;
    }
    let index: usize = std::env::var(ROLLBACK_CHILD_INDEX)
        .expect("父进程必须设置图型下标")
        .parse()
        .expect("图型下标是整数");
    let mode = DiagramMode::ALL[index];
    assert_eq!(
        engine::engine_for(mode),
        RenderEngine::MermaidText,
        "{mode:?} 未遵循按图型回退"
    );
    let control = if mode == DiagramMode::Flowchart {
        DiagramMode::Sequence
    } else {
        DiagramMode::Flowchart
    };
    assert_eq!(
        engine::engine_for(control),
        RenderEngine::Limu,
        "{control:?} 不应被 {mode:?} 的覆盖影响"
    );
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
