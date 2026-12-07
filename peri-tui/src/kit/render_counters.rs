//! 空闲渲染计数（`PERI_RENDER_TIMING=1` 启用）。
//!
//! 只做诊断：心跳写入与整树 update/draw 的计数，不改变渲染路径。
//! 计数 `enabled()` 关闭时直接跳过，空闲测量不影响候选行为。

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

static ANIMATION_HEARTBEATS: AtomicU64 = AtomicU64::new(0);
static WATCHDOG_HEARTBEATS: AtomicU64 = AtomicU64::new(0);
static FRAME_UPDATES: AtomicU64 = AtomicU64::new(0);
static FRAME_DRAWS: AtomicU64 = AtomicU64::new(0);

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("PERI_RENDER_TIMING")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    })
}

pub(crate) fn record_animation_heartbeat() {
    if enabled() {
        ANIMATION_HEARTBEATS.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn record_watchdog_heartbeat() {
    if enabled() {
        WATCHDOG_HEARTBEATS.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn record_frame_update() {
    if enabled() {
        FRAME_UPDATES.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn record_frame_draw() {
    if enabled() {
        FRAME_DRAWS.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counters {
    animation_heartbeats: u64,
    watchdog_heartbeats: u64,
    frame_updates: u64,
    frame_draws: u64,
}

fn snapshot() -> Counters {
    Counters {
        animation_heartbeats: ANIMATION_HEARTBEATS.load(Ordering::Relaxed),
        watchdog_heartbeats: WATCHDOG_HEARTBEATS.load(Ordering::Relaxed),
        frame_updates: FRAME_UPDATES.load(Ordering::Relaxed),
        frame_draws: FRAME_DRAWS.load(Ordering::Relaxed),
    }
}

/// 启用诊断时每 10 秒打一行增量；未启用返回 `None`。
pub(crate) fn spawn_reporter(shutdown: CancellationToken) -> Option<tokio::task::JoinHandle<()>> {
    if !enabled() {
        return None;
    }
    Some(tokio::spawn(async move {
        let mut last = snapshot();
        let mut interval = peri_time::interval(Duration::from_secs(10));
        interval.set_missed_tick_behavior(peri_time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = interval.tick() => {
                    let now = snapshot();
                    tracing::info!(
                        target: "peri.render_counters",
                        process_id = std::process::id(),
                        animation_heartbeats = now.animation_heartbeats - last.animation_heartbeats,
                        watchdog_heartbeats = now.watchdog_heartbeats - last.watchdog_heartbeats,
                        frame_updates = now.frame_updates - last.frame_updates,
                        frame_draws = now.frame_draws - last.frame_draws,
                        "render counters (10s window)"
                    );
                    last = now;
                }
            }
        }
    }))
}
