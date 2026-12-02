//! 请求合并：一个 in-flight + 一个最新待执行请求。
//!
//! 保护验收条件「高频缩放/连续滚轮只保留最终帧」：合并槽被后来的请求替换，
//! 完成后只启动最新一个；重置后的迟到完成不能再占用槽位。

use super::*;

fn stamp(n: u8) -> DecodeStamp {
    DecodeStamp {
        session: 1,
        epoch: 2,
        source: ViewerSourceId::File(format!("/tmp/{n}.png")),
        version: 3,
    }
}

#[test]
fn stage_keeps_single_inflight_and_latest_pending() {
    let mut stage: Stage<DecodeJob> = Stage::default();
    let a = DecodeJob {
        stamp: stamp(1),
        source: ViewerSourceId::File("/tmp/a.png".to_string()),
    };
    let b = DecodeJob {
        stamp: stamp(2),
        source: ViewerSourceId::File("/tmp/b.png".to_string()),
    };
    let c = DecodeJob {
        stamp: stamp(3),
        source: ViewerSourceId::File("/tmp/c.png".to_string()),
    };

    let StageSubmit::Start { ticket, .. } = stage.submit(a.clone()) else {
        panic!("空闲时应启动");
    };
    assert_eq!(stage.inflight_len(), 1);
    assert_eq!(stage.pending_len(), 0);

    // 同版本重复请求不重复起线程，也不占合并槽。
    assert_eq!(stage.submit(a), StageSubmit::Ignored);
    assert_eq!(stage.pending_len(), 0);

    // 不同版本请求合并到最新。
    assert_eq!(stage.submit(b), StageSubmit::Merged);
    assert_eq!(stage.submit(c.clone()), StageSubmit::Merged);
    assert_eq!(stage.inflight_len(), 1);
    assert_eq!(stage.pending_len(), 1);

    let completion = stage.complete(ticket);
    assert!(completion.accepted);
    let (next_ticket, next_job) = completion.next.expect("应启动合并后的最新请求");
    assert_eq!(next_job, c, "中间请求被合并丢弃");
    assert_eq!(stage.inflight_len(), 1);
    assert_eq!(stage.pending_len(), 0);

    // 旧 ticket 的迟到完成不再被接受。
    assert!(!stage.complete(ticket).accepted);
    // 当前请求完成后没有待执行任务，槽位清空。
    let completion = stage.complete(next_ticket);
    assert!(completion.accepted);
    assert!(completion.next.is_none());
    assert_eq!(stage.inflight_len(), 0);
}

#[test]
fn clear_drops_pending_and_rejects_late_completion() {
    let mut stage: Stage<DecodeJob> = Stage::default();
    let a = DecodeJob {
        stamp: stamp(1),
        source: ViewerSourceId::File("/tmp/a.png".to_string()),
    };
    let b = DecodeJob {
        stamp: stamp(2),
        source: ViewerSourceId::File("/tmp/b.png".to_string()),
    };
    let StageSubmit::Start { ticket, .. } = stage.submit(a) else {
        panic!("空闲时应启动");
    };
    assert_eq!(stage.submit(b), StageSubmit::Merged);
    stage.clear();
    assert_eq!(stage.inflight_len(), 0);
    assert_eq!(stage.pending_len(), 0);
    let completion = stage.complete(ticket);
    assert!(!completion.accepted);
    assert!(completion.next.is_none());

    // ticket 计数不重置：新请求不会复用旧 ticket。
    let c = DecodeJob {
        stamp: stamp(3),
        source: ViewerSourceId::File("/tmp/c.png".to_string()),
    };
    let StageSubmit::Start { ticket, .. } = stage.submit(c) else {
        panic!("清空后应能重新启动");
    };
    assert_ne!(ticket, 1);
}

#[test]
fn queue_caps_pending_outcomes_without_unbounded_growth() {
    // 结果队列只为吸收重置前迟到的完成事件；容量固定，丢弃最旧。
    let mut queue = Queue::default();
    for n in 0..(MAX_OUTCOMES + 3) as u8 {
        push_decode(
            &mut queue,
            DecodeOutcome {
                stamp: stamp(n),
                result: Err("test"),
            },
        );
    }
    assert_eq!(queue.decode_outcomes.len(), MAX_OUTCOMES);
    assert_eq!(
        queue
            .decode_outcomes
            .front()
            .map(|outcome| outcome.stamp.source.clone()),
        Some(stamp(3).source),
        "最旧结果被丢弃"
    );
}
