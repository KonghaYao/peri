//! 详情全图的后台任务：独立线程、代数丢弃与 `LayoutKind::Full` 几何缓存。
//!
//! 按 `f` 只提交任务，面板立即显示「全图生成中…」；结果在后台线程渲染，完成后
//! 校验代数与当前详情身份再发布。limu 是同步纯函数，无法中断，取消 = 代数失效
//! 并丢弃结果。线程与预览排版队列分开：预览有 150 ms 首帧目标，秒级全图塞进
//! 同一串行 worker 会让聊天预览明显停滞。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use peri_tui_components::mermaid::engine::{self, RenderEngine};
use peri_tui_components::mermaid::stream::DiagramMode;
use ratatui_kit::prelude::Atom as AtomStatic;

use super::detail::{MERMAID_DETAIL, MermaidDetail};
use super::store;
use crate::kit::markdown::MermaidFenceKey;

/// 详情全图的发布状态；面板订阅它，失败/生成中都只给短文案。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FullState {
    Idle,
    Pending {
        width: usize,
        engine: RenderEngine,
    },
    Ready {
        lines: Arc<Vec<String>>,
        width: usize,
        engine: RenderEngine,
    },
    Failed {
        reason: String,
        width: usize,
    },
}

pub(crate) static MERMAID_FULL: AtomStatic<FullState> = AtomStatic::new(|| FullState::Idle);

/// 一条全图任务：提交时固化详情身份、引擎与列宽，worker 不再读环境。
struct FullJob {
    generation: u64,
    key: MermaidFenceKey,
    mode: DiagramMode,
    engine: RenderEngine,
    source: Arc<String>,
    width: usize,
}

struct FullHub {
    state: Mutex<FullHubState>,
    wake: Condvar,
}

struct FullHubState {
    generation: u64,
    pending: Option<FullJob>,
}

static HUB: OnceLock<Arc<FullHub>> = OnceLock::new();
static WORKER_STARTED: AtomicBool = AtomicBool::new(false);

fn hub() -> &'static Arc<FullHub> {
    HUB.get_or_init(|| {
        Arc::new(FullHub {
            state: Mutex::new(FullHubState {
                generation: 0,
                pending: None,
            }),
            wake: Condvar::new(),
        })
    })
}

fn lock_state(hub: &FullHub) -> std::sync::MutexGuard<'_, FullHubState> {
    hub.state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 当前全图状态快照；面板与测试只读这一份。
#[must_use]
pub(crate) fn state() -> FullState {
    MERMAID_FULL.state().read().clone()
}

/// 取消并清空全图状态：Esc / 关闭 / 换图 / 切会话都走这里。
///
/// 代数 +1 使在跑任务的结果过期；正在展示的行由面板持有的 `Arc` 释放。
pub(crate) fn invalidate() {
    let mut shared = lock_state(hub());
    shared.generation = shared.generation.wrapping_add(1);
    shared.pending = None;
    drop(shared);
    *MERMAID_FULL.state().write() = FullState::Idle;
}

/// 请求详情全图：命中几何缓存时同步 Ready，否则入队（最新覆盖旧的）。
///
/// `width` 是当前面板内容宽度，也是几何键的一部分；宽度变化后需要再次按 `f`。
pub(crate) fn request(detail: &MermaidDetail, width: usize) {
    let width = width.max(1);
    let engine = store::policy().engine_for(detail.mode);
    tracing::debug!(
        target: "mermaid",
        open_start = detail.key.open_start,
        message_width = detail.width,
        width,
        engine = engine.label(),
        "requesting mermaid full render"
    );
    if let FullState::Ready {
        width: ready_width,
        engine: ready_engine,
        ..
    } = state()
        && ready_width == width
        && ready_engine == engine
    {
        return;
    }
    let source = Arc::new(detail.source.clone());
    if let Some(lines) = store::cached_full(engine, &source, width) {
        *MERMAID_FULL.state().write() = FullState::Ready {
            lines,
            width,
            engine,
        };
        return;
    }
    {
        let mut shared = lock_state(hub());
        shared.generation = shared.generation.wrapping_add(1);
        shared.pending = Some(FullJob {
            generation: shared.generation,
            key: detail.key.clone(),
            mode: detail.mode,
            engine,
            source,
            width,
        });
    }
    *MERMAID_FULL.state().write() = FullState::Pending { width, engine };
    start_worker();
    hub().wake.notify_one();
}

/// 启动唯一的全图线程。重复调用无副作用；测试走 [`drain_full_jobs_now`] 同步执行。
fn start_worker() {
    if cfg!(test) {
        // 测试里不启动常驻线程：`drain_full_jobs_now` 提供确定性执行点。
        return;
    }
    if WORKER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let hub = Arc::clone(hub());
    let spawned = std::thread::Builder::new()
        .name("peri-mermaid-detail".to_string())
        .spawn(move || run_worker(hub));
    if let Err(error) = spawned {
        WORKER_STARTED.store(false, Ordering::SeqCst);
        tracing::warn!(target: "mermaid", %error, "failed to start mermaid detail worker");
    }
}

fn run_worker(hub: Arc<FullHub>) {
    let mut shared = lock_state(&hub);
    loop {
        let job = loop {
            if let Some(job) = shared.pending.take() {
                break job;
            }
            shared = hub
                .wake
                .wait(shared)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        };
        drop(shared);
        run_job(job);
        shared = lock_state(&hub);
    }
}

/// 执行一条任务并按代数/详情身份决定是否发布。
fn run_job(job: FullJob) {
    let result = engine::render_full_with(job.engine, job.source.as_str(), job.mode, job.width);
    let still_current = {
        let shared = lock_state(hub());
        shared.generation == job.generation
    };
    if !still_current {
        tracing::debug!(
            target: "mermaid",
            open_start = job.key.open_start,
            "discarding stale mermaid full render"
        );
        return;
    }
    let detail_matches = MERMAID_DETAIL
        .state()
        .read()
        .as_ref()
        .is_some_and(|detail| {
            detail.key == job.key && detail.mode == job.mode && detail.source == *job.source
        });
    if !detail_matches {
        tracing::debug!(
            target: "mermaid",
            open_start = job.key.open_start,
            "discarding mermaid full render for a closed detail"
        );
        return;
    }
    match result {
        Ok(output) => {
            let lines = output.into_lines();
            store::store_full(
                job.engine,
                Arc::clone(&job.source),
                job.width,
                Arc::clone(&lines),
            );
            *MERMAID_FULL.state().write() = FullState::Ready {
                lines,
                width: job.width,
                engine: job.engine,
            };
        }
        Err(error) => {
            *MERMAID_FULL.state().write() = FullState::Failed {
                reason: error.reason().to_string(),
                width: job.width,
            };
        }
    }
    store::notify_render();
}

/// 测试专用：同步执行所有排队任务（latest-wins 后只剩最后一次请求）。
#[cfg(test)]
pub(crate) fn drain_full_jobs_now() {
    loop {
        let job = {
            let mut shared = lock_state(hub());
            shared.pending.take()
        };
        let Some(job) = job else {
            break;
        };
        run_job(job);
    }
}

#[cfg(test)]
#[path = "full_test.rs"]
mod tests;
