//! 任务分派：引擎在提交时从策略快照写进 `RenderJob`，worker 按显式引擎渲染；
//! 帧记录**实际生产者**（limu 回退 mermaid-text 时按后者）。

use super::*;

const PIE: &str = include_str!("../testdata/pie.mmd");

/// 提交时选 limu 的任务就按 limu 渲染，选 mermaid-text 的就按 mermaid-text 渲染；
/// 结果与「进程级当前选谁」无关（状态机各自持有一份策略快照）。
#[test]
fn job_engine_is_resolved_at_submit_time() {
    let now = Instant::now();
    let source = fence("flowchart LR\nA[\"请求入口\"] --> B[\"鉴权服务\"]\n", false);
    let mut frames: Vec<Vec<String>> = Vec::new();
    for (policy, expected) in [
        (text_policy(), RenderEngine::MermaidText),
        (limu_policy(), RenderEngine::Limu),
    ] {
        let mut engine = PreviewEngine::with_policy(policy);
        engine.observe(key("m1"), &source, 40, false, now);
        let job = engine.take_due(now).expect("preview is due");
        assert_eq!(job.engine, expected, "提交时从策略快照解析引擎");
        let result = render_job(&job).expect("explicit engine renders");
        assert_eq!(
            result.engine(),
            expected,
            "显式引擎决定实际排版者，不再读进程级选择"
        );
        let reference =
            engine::render_inline_with(expected, job.source.as_str(), job.mode, job.width)
                .expect("reference render");
        assert_eq!(result.lines(), reference.lines());
        frames.push(result.lines().to_vec());
        assert!(engine.complete(job, Ok(result), now));
    }
    assert_ne!(
        frames[0], frames[1],
        "两个后端对同一源码给出不同帧，不能用同一份结果冒充"
    );
}

/// 别的状态机（不同引擎世代）不得写回本实例的运行结果。
#[test]
fn a_job_from_another_policy_cannot_publish() {
    let now = Instant::now();
    let source = fence("flowchart LR\nA-->B\n", false);
    let mut limu = limu_engine();
    limu.observe(key("m1"), &source, 40, false, now);
    let job = limu.take_due(now).expect("limu preview is due");

    let mut text = text_engine();
    text.observe(key("m1"), &source, 40, false, now);
    let text_job = text.take_due(now).expect("text preview is due");
    assert_ne!(job.engine, text_job.engine);

    let output = render_job(&job).expect("render");
    assert!(
        !text.complete(job, Ok(output), now),
        "任务携带的引擎与运行记录不一致时必须丢弃"
    );
}

/// pie 由 limu 直接绘制；真正 unsupported 时透明回退 mermaid-text，帧必须报告实际生产者。
#[test]
fn limu_fallback_frames_report_mermaid_text() {
    let pie = engine::render_inline_with(RenderEngine::Limu, PIE, DiagramMode::Pie, 80)
        .expect("pie renders with limu");
    assert_eq!(pie.engine(), RenderEngine::Limu);
    let pie_text = pie.lines().join("\n");
    assert!(pie_text.contains("Dogs"), "{pie_text}");

    // 真正未支持场景：limu detector 大小写敏感，大写 `FLOWCHART` 报 Unsupported，
    // 分派层透明回退 mermaid-text 一次，帧报告实际生产者。
    let source = "FLOWCHART LR\nA-->B\n";
    let output = engine::render_inline_with(RenderEngine::Limu, source, DiagramMode::Flowchart, 80)
        .expect("uppercase flowchart falls back to mermaid-text");
    assert_eq!(output.engine(), RenderEngine::MermaidText);
    assert!(!output.lines().is_empty());
}

/// 发布路径以帧的实际生产者为准确认后端：横滚策略与诊断都按它走。
#[test]
fn published_frame_engine_tracks_the_actual_producer() {
    let now = Instant::now();
    let mut engine = limu_engine();
    let source = fence("flowchart LR\nA-->B\n", false);
    engine.observe(key("m1"), &source, 40, false, now);
    let job = engine.take_due(now).expect("preview is due");

    // 用 mermaid-text 的输出充当 limu 的回退结果。
    let fallback = engine::render_inline_with(
        RenderEngine::MermaidText,
        job.source.as_str(),
        job.mode,
        job.width,
    )
    .expect("fallback render");
    assert!(engine.complete(job, Ok(fallback), now));

    match engine.view(&key("m1")).expect("state").content {
        PreviewContent::Frame {
            engine: producer,
            layout_bytes,
            ..
        } => {
            assert_eq!(producer, RenderEngine::MermaidText);
            assert_eq!(
                layout_bytes, 0,
                "limu 预览帧（含回退结果）不进共享几何缓存，不计入 transcript 预算"
            );
        }
        PreviewContent::Source => panic!("expected a published frame"),
    }
}
