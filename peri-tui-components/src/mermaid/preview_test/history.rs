//! 历史重放：闭合正文与一次性终稿逐行相等，未闭合与冻结输入同一提示口径。

use super::*;

#[test]
fn history_rebuild_uses_the_same_final_function() {
    let full = "graph TD\nA-->B\nB-->C\n";
    let replay = rebuild_history(text_policy(), &fence(full, true), 60, None);
    let expected = text_policy()
        .render_final(full, DiagramMode::Flowchart, 60)
        .expect("one-shot render")
        .lines()
        .join("\n");
    assert_eq!(replay.mode, DiagramMode::Flowchart);
    assert_eq!(
        frame_text(&PreviewView {
            content: replay.content,
            notice: replay.notice,
        }),
        expected
    );
}

#[test]
fn unclosed_history_rebuilds_the_last_trusted_preview() {
    let replay = rebuild_history(
        text_policy(),
        &fence("graph TD\nA-->B\nC--", false),
        60,
        None,
    );
    assert_eq!(replay.notice, Some(PreviewNotice::Unclosed));
    match replay.content {
        PreviewContent::Frame { lines, tail, .. } => {
            assert!(lines.join("\n").contains('A'));
            assert_eq!(tail, "C--");
        }
        PreviewContent::Source => panic!("expected the last trusted frame"),
    }

    let interrupted = rebuild_history(
        text_policy(),
        &fence("graph TD\nA-->B\nC--", false),
        60,
        Some("timeout"),
    );
    assert_eq!(
        interrupted.notice,
        Some(PreviewNotice::Interrupted("timeout".to_string()))
    );
}

#[test]
fn history_rebuild_keeps_the_full_source_when_the_closed_fence_fails_validation() {
    let replay = rebuild_history(
        text_policy(),
        &fence("graph TD\nA-->B\nthis is not valid\n", true),
        60,
        None,
    );
    assert!(matches!(replay.content, PreviewContent::Source));
    match replay.notice {
        Some(PreviewNotice::Failed(reason)) => {
            assert!(reason.contains("unrecognized"), "{reason}");
        }
        other => panic!("unexpected notice: {other:?}"),
    }
}

#[test]
fn block_history_replay_matches_the_closed_final() {
    const BLOCK: &str = include_str!("../testdata/block_nested_anonymous.mmd");
    let replay = rebuild_history(limu_policy(), &fence(BLOCK, true), 80, None);
    assert_eq!(replay.mode, DiagramMode::Block);
    let expected = limu_policy()
        .render_final(BLOCK, DiagramMode::Block, 80)
        .expect("limu renders block")
        .lines()
        .join("\n");
    assert_eq!(
        frame_text(&PreviewView {
            content: replay.content,
            notice: replay.notice,
        }),
        expected,
        "历史重开必须与一次性终稿逐行相等"
    );

    let open = rebuild_history(limu_policy(), &fence(BLOCK, false), 80, None);
    assert!(matches!(open.content, PreviewContent::Source));
    assert_eq!(open.notice, Some(PreviewNotice::Unclosed));
}

/// 未闭合提示与冻结的一次性输入同一口径：流式图型给「最后可信帧 + 未闭合」，
/// 非流式/block 只给「未闭合」，不出现只属于历史路径的第三种说法。
#[test]
fn unclosed_history_matches_the_frozen_one_shot_notice() {
    let now = Instant::now();
    for (name, source, policy) in [
        ("flowchart", "graph TD\nA-->B\nC--", text_policy()),
        ("sequence", "sequenceDiagram\nA->>B: hi\nB--", text_policy()),
        ("block", "block-beta\n  A B\n", limu_policy()),
        ("state", "stateDiagram-v2\n[*] --> A\n", text_policy()),
    ] {
        let mut engine = PreviewEngine::with_policy(policy);
        let view = engine.observe(key(name), &fence(source, false), 60, true, now);
        let _ = publish(&mut engine, now);
        let live = engine.view(&key(name)).expect("state");
        let replay = rebuild_history(policy, &fence(source, false), 60, None);

        assert_eq!(replay.notice, live.notice, "{name} 的未闭合提示必须一致");
        assert_eq!(view.notice, live.notice, "{name} 的冻结提示在发布前后一致");
        match (&replay.content, &live.content) {
            (
                PreviewContent::Frame {
                    lines: replay_lines,
                    tail: replay_tail,
                    ..
                },
                PreviewContent::Frame {
                    lines: live_lines,
                    tail: live_tail,
                    ..
                },
            ) => {
                assert_eq!(replay_lines, live_lines, "{name} 的帧内容一致");
                assert_eq!(replay_tail, live_tail, "{name} 的未确认尾部一致");
            }
            (PreviewContent::Source, PreviewContent::Source) => {}
            (replay, live) => panic!("{name} 的内容口径不一致: {replay:?} vs {live:?}"),
        }
    }
}
