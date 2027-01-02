//! 进入会话时的 context 占用展示（设计 §2.2）。
//!
//! 已保存的 `threads.context_usage_tokens` 只是最后提交的展示快照，不是本次请求的
//! 精确 usage；百分比按当前有效 context window 现算。启动载荷缺失或值为 NULL 时
//! 保持「未知」，不得落成 0%。

use serde_json::Value;

use super::atoms::{CONTEXT_USAGE, ContextUsage, RENDER_HEARTBEAT};

/// 从 `session/resume` 响应读取服务端已保存的占用快照。
///
/// 旧服务端没有该字段，按未知处理（缺失即未知）。
pub(crate) fn from_load_response(response: &Value) -> ContextUsage {
    let tokens = response
        .pointer("/_meta/peri.contextUsage/tokens")
        .and_then(Value::as_u64);
    let window = response
        .pointer("/_meta/peri.contextUsage/window")
        .and_then(Value::as_u64);
    ContextUsage::from_tokens(tokens, window)
}

/// 进入会话时先显示已保存值；未知也覆盖，避免沿用上一会话的百分比。
pub(crate) fn establish_session_usage(usage: ContextUsage) {
    *CONTEXT_USAGE.state().write() = Some(usage);
    touch();
}

/// 运行期快照覆盖展示值。`has_usage` 为 false 表示 tracker 尚无有效占用（首轮或
/// 早退），此时保留现有展示（可能是进入时的已保存值），不写成 0%。
pub(crate) fn apply_state_snapshot(tokens: u64, has_usage: bool, window: Option<u64>) {
    let (true, Some(window)) = (has_usage, window) else {
        return;
    };
    *CONTEXT_USAGE.state().write() = Some(ContextUsage::Known { tokens, window });
    touch();
}

/// 当前展示的上下文占用快照（`None`/`Unknown` 都表示未知）。
pub(crate) fn current_usage() -> Option<ContextUsage> {
    *CONTEXT_USAGE.state().read()
}

/// 压缩前后的占用百分比，四舍五入口径与 composer 状态栏一致。
/// 任一侧未知或窗口无效时返回 `None`，不猜测百分比。
pub(crate) fn usage_transition(
    before: Option<ContextUsage>,
    after: Option<ContextUsage>,
) -> Option<(u64, u64)> {
    let before = before?.percent()?;
    let after = after?.percent()?;
    Some((before.round() as u64, after.round() as u64))
}

/// 用压缩事件自带的前后估算与当前有效 window 计算百分比变化。
///
/// ACP 事件只透传 `estimated_tokens_after` 与 `estimated_tokens_saved`，生产侧
/// `estimated_tokens_saved = estimated_tokens_before.saturating_sub(after)` 且
/// `after` 为刷新后的真实压缩后估算，故 `after > 0` 时用 `after + saved` 还原
/// 压缩前估算（生成期增长到高于 before 时 saved 为 0，不虚报回落）。
/// `after == 0`（旧事件缺字段或未测量）或窗口未知时返回 `None`，由调用方回退到状态栏快照。
pub(crate) fn compact_event_usage_transition(
    stored: Option<ContextUsage>,
    estimated_tokens_after: u64,
    estimated_tokens_saved: u64,
) -> Option<(u64, u64)> {
    let Some(ContextUsage::Known { window, .. }) = stored else {
        return None;
    };
    if estimated_tokens_after == 0 {
        return None;
    }
    let before = ContextUsage::Known {
        tokens: estimated_tokens_after.saturating_add(estimated_tokens_saved),
        window,
    };
    let after = ContextUsage::Known {
        tokens: estimated_tokens_after,
        window,
    };
    usage_transition(Some(before), Some(after))
}

/// 压缩完成后用事件携带的压缩后估算立即刷新展示值，避免等待下一次 Act 的
/// `StateSnapshotMeta`。旧事件缺省 `estimated_tokens_after` 为 0 时退化为按节省量扣减。
/// 返回是否实际更新了已知占用。
pub(crate) fn apply_compact_estimate(
    estimated_tokens_after: u64,
    estimated_tokens_saved: u64,
) -> bool {
    let current = *CONTEXT_USAGE.state().read();
    let Some(ContextUsage::Known { tokens, window }) = current else {
        return false;
    };
    if window == 0 {
        return false;
    }
    let next_tokens = if estimated_tokens_after > 0 {
        estimated_tokens_after
    } else if estimated_tokens_saved > 0 && estimated_tokens_saved <= tokens {
        tokens - estimated_tokens_saved
    } else {
        return false;
    };
    *CONTEXT_USAGE.state().write() = Some(ContextUsage::Known {
        tokens: next_tokens,
        window,
    });
    touch();
    true
}

fn touch() {
    RENDER_HEARTBEAT.set(RENDER_HEARTBEAT.get().wrapping_add(1));
}

#[cfg(test)]
#[path = "context_usage_test.rs"]
mod tests;
