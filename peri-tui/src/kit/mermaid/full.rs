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
    /// 最近一次请求的详情身份与宽度：worker 完成校验必须仍对应它。
    latest_key: Option<MermaidFenceKey>,
    latest_source: Option<Arc<String>>,
    latest_width: Option<usize>,
}

static HUB: OnceLock<Arc<FullHub>> = OnceLock::new();
static WORKER_STARTED: AtomicBool = AtomicBool::new(false);
/// 测试注入：让下一次 `start_worker` 返回失败，覆盖「线程起不来」的发布路径。
#[cfg(test)]
static FAIL_NEXT_WORKER_START: AtomicBool = AtomicBool::new(false);

fn hub() -> &'static Arc<FullHub> {
    HUB.get_or_init(|| {
        Arc::new(FullHub {
            state: Mutex::new(FullHubState {
                generation: 0,
                pending: None,
                latest_key: None,
                latest_source: None,
                latest_width: None,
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

/// 当前全图状态快照；测试只读这一份。
#[cfg(test)]
#[must_use]
pub(crate) fn state() -> FullState {
    MERMAID_FULL.state().read().clone()
}

/// 取消并清空全图状态：Esc / 关闭 / 换图 / 切会话都走这里。
///
/// 代数 +1 使在跑任务的结果过期；`Idle` 与代数/排队在同一临界区写入，worker
/// 的完成校验不会落在「已取消但尚未清空」的窗口里。正在展示的行由面板持有的
/// `Arc` 释放。
pub(crate) fn invalidate() {
    let mut shared = lock_state(hub());
    shared.generation = shared.generation.wrapping_add(1);
    shared.pending = None;
    shared.latest_key = None;
    shared.latest_source = None;
    shared.latest_width = None;
    *MERMAID_FULL.state().write() = FullState::Idle;
}

/// 请求详情全图：命中几何缓存时同步 Ready，否则入队（最新覆盖旧的）。
///
/// `width` 是当前面板内容宽度，也是几何键的一部分；宽度变化后需要再次按 `f`。
/// 缓存命中也推进代数并清空排队：旧宽度任务因此失效，且 Ready 与 worker 发布
/// 在同一临界区串行。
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
    let source = Arc::new(detail.source.clone());
    let hub = hub();
    let generation;
    {
        let mut shared = lock_state(hub);
        let ready_current = matches!(
            &*MERMAID_FULL.state().read(),
            FullState::Ready {
                width: ready_width,
                engine: ready_engine,
                ..
            } if *ready_width == width && *ready_engine == engine
        ) && shared.latest_key.as_ref() == Some(&detail.key)
            && shared.latest_source.as_deref() == Some(&*source);
        if ready_current {
            return;
        }
        shared.generation = shared.generation.wrapping_add(1);
        generation = shared.generation;
        shared.latest_key = Some(detail.key.clone());
        shared.latest_source = Some(Arc::clone(&source));
        shared.latest_width = Some(width);
        if let Some(lines) = store::cached_full(engine, &source, width) {
            shared.pending = None;
            *MERMAID_FULL.state().write() = FullState::Ready {
                lines,
                width,
                engine,
            };
            return;
        }
        shared.pending = Some(FullJob {
            generation,
            key: detail.key.clone(),
            mode: detail.mode,
            engine,
            source,
            width,
        });
        *MERMAID_FULL.state().write() = FullState::Pending { width, engine };
    }
    if let Err(error) = start_worker() {
        publish_start_failure(generation, width, &error);
        return;
    }
    hub.wake.notify_one();
}

/// 线程启动失败：撤销本次请求并给出短失败原因；`WORKER_STARTED` 已复位，可重试。
fn publish_start_failure(generation: u64, width: usize, error: &std::io::Error) {
    let mut shared = lock_state(hub());
    if shared.generation != generation {
        return;
    }
    shared.pending = None;
    *MERMAID_FULL.state().write() = FullState::Failed {
        reason: short_reason(format!("failed to start full render worker: {error}")),
        width,
    };
}

/// 启动唯一的全图线程。重复调用无副作用；测试走 [`drain_full_jobs_now`] 同步执行。
fn start_worker() -> Result<(), std::io::Error> {
    if cfg!(test) {
        // 测试里不启动常驻线程：`drain_full_jobs_now` 提供确定性执行点。
        #[cfg(test)]
        if FAIL_NEXT_WORKER_START.swap(false, Ordering::SeqCst) {
            return Err(std::io::Error::other("injected worker start failure"));
        }
        return Ok(());
    }
    if WORKER_STARTED.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let hub = Arc::clone(hub());
    let spawned = std::thread::Builder::new()
        .name("peri-mermaid-detail".to_string())
        .spawn(move || run_worker(hub));
    if let Err(error) = spawned {
        WORKER_STARTED.store(false, Ordering::SeqCst);
        tracing::warn!(target: "mermaid", %error, "failed to start mermaid detail worker");
        return Err(error);
    }
    Ok(())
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

/// 执行一条任务，并在同一临界区完成代数/详情/宽度校验与发布。
///
/// 渲染本身在锁外执行；进锁后只需核对最新请求仍指向这份源码与宽度。校验、
/// 几何入库与 `MERMAID_FULL` 写入都持有 hub 锁，`invalidate()` 也在同一把锁内
/// 写 `Idle`，因此取消不会落在「校验通过但尚未发布」的窗口里。
fn run_job(job: FullJob) {
    let result = engine::render_full_with(job.engine, job.source.as_str(), job.mode, job.width);
    let shared = lock_state(hub());
    let current = shared.generation == job.generation
        && shared.latest_width == Some(job.width)
        && shared.latest_key.as_ref() == Some(&job.key)
        && shared
            .latest_source
            .as_ref()
            .is_some_and(|source| **source == *job.source);
    if !current {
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
            // 失败不入几何；成功入库与 Ready 发布同属一个临界区。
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
                reason: short_reason(error.reason()),
                width: job.width,
            };
        }
    }
    drop(shared);
    store::notify_render();
}

/// 失败原因压成单行并限长：面板只显示短原因，完整源码仍在源码页。
fn short_reason(reason: impl std::fmt::Display) -> String {
    let text = reason.to_string().replace(['\n', '\r'], " ");
    if text.chars().count() > 160 {
        text.chars().take(157).chain(['…']).collect()
    } else {
        text
    }
}

/// 测试注入：让下一次 `start_worker` 失败。
#[cfg(test)]
fn fail_next_worker_start_for_test() {
    FAIL_NEXT_WORKER_START.store(true, Ordering::SeqCst);
}

/// 测试注入：取走排队任务但不执行，模拟 worker 已开始一次渲染。
#[cfg(test)]
fn take_pending_for_test() -> Option<FullJob> {
    lock_state(hub()).pending.take()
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
