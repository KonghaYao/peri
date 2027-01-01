use serde_json::json;
use serial_test::serial;

use super::CONTEXT_USAGE;
use super::ContextUsage;

fn restore(previous: Option<ContextUsage>) {
    *CONTEXT_USAGE.state().write() = previous;
}

/// 有保存值：进入会话即用已保存 token 与当前 window 计算百分比。
#[test]
#[serial]
fn saved_value_is_shown_with_the_current_window() {
    let previous = *CONTEXT_USAGE.state().read();
    let usage = super::from_load_response(&json!({
        "_meta": {"peri.contextUsage": {"tokens": 50_000, "window": 200_000}},
    }));
    super::establish_session_usage(usage);
    let shown = (*CONTEXT_USAGE.state().read()).expect("进入会话后必须有展示值");
    assert_eq!(
        shown,
        ContextUsage::Known {
            tokens: 50_000,
            window: 200_000,
        }
    );
    assert_eq!(shown.percent(), Some(25.0));
    restore(previous);
}

/// 值为 NULL：显式未知，不能落到 0%。
#[test]
#[serial]
fn null_saved_value_is_unknown_not_zero() {
    let previous = *CONTEXT_USAGE.state().read();
    let usage = super::from_load_response(&json!({
        "_meta": {"peri.contextUsage": {"tokens": null, "window": 200_000}},
    }));
    super::establish_session_usage(usage);
    let shown = (*CONTEXT_USAGE.state().read()).expect("未知也是明确的展示状态");
    assert_eq!(shown, ContextUsage::Unknown);
    assert_eq!(shown.percent(), None, "未知不得被当成 0%");
    restore(previous);
}

/// 压缩完成时立即用估算值刷新已知占用，并保留当前 window。
#[test]
#[serial]
fn compact_estimate_updates_known_usage_immediately() {
    let previous = *CONTEXT_USAGE.state().read();
    super::establish_session_usage(ContextUsage::Known {
        tokens: 194_713,
        window: 204_800,
    });
    let heartbeat = crate::kit::atoms::RENDER_HEARTBEAT.get();

    super::apply_compact_estimate(72_780, 121_933);

    assert_eq!(
        *CONTEXT_USAGE.state().read(),
        Some(ContextUsage::Known {
            tokens: 72_780,
            window: 204_800,
        })
    );
    assert_ne!(
        crate::kit::atoms::RENDER_HEARTBEAT.get(),
        heartbeat,
        "刷新上下文占用必须触发重绘"
    );

    // 旧事件缺省 estimated_tokens_after：按节省量从当前占用扣减。
    super::apply_compact_estimate(0, 2_780);
    assert_eq!(
        *CONTEXT_USAGE.state().read(),
        Some(ContextUsage::Known {
            tokens: 70_000,
            window: 204_800,
        })
    );

    // 节省量超过当前占用时不猜测 0%，保持原值等待下一次 StateSnapshot。
    super::apply_compact_estimate(0, 999_999);
    assert_eq!(
        *CONTEXT_USAGE.state().read(),
        Some(ContextUsage::Known {
            tokens: 70_000,
            window: 204_800,
        })
    );

    // 未知占用不凭空生成百分比。
    super::establish_session_usage(ContextUsage::Unknown);
    super::apply_compact_estimate(72_780, 121_933);
    assert_eq!(*CONTEXT_USAGE.state().read(), Some(ContextUsage::Unknown));
    restore(previous);
}

/// window 变化：同一批 token 的百分比按当前有效 window 重算。
#[test]
#[serial]
fn percentage_follows_the_current_window() {
    let previous = *CONTEXT_USAGE.state().read();
    super::establish_session_usage(ContextUsage::Known {
        tokens: 50_000,
        window: 200_000,
    });
    assert_eq!(
        (*CONTEXT_USAGE.state().read()).expect("已保存值").percent(),
        Some(25.0)
    );

    super::apply_state_snapshot(50_000, true, Some(400_000));

    assert_eq!(
        (*CONTEXT_USAGE.state().read())
            .expect("运行期快照")
            .percent(),
        Some(12.5),
        "百分比必须按新的有效 window 计算"
    );
    restore(previous);
}
