//! 图几何缓存：共享排版结果，按源码、精确列宽、引擎版本与排版参数区分。
//!
//! 主题只影响着色（`display` 在打印时上色），不参与键；窗口高度只影响展示
//! 模式，也不参与键。相同模板的两张图命中同一份几何，字节只计价一次。

use std::collections::HashMap;
use std::sync::Arc;

use super::engine::RenderEngine;

/// mermaid-text 的上游版本或排版选项语义变化时递增，使旧几何失效。
pub(crate) const MERMAID_TEXT_ENGINE_VERSION: u32 = 1;
/// limu / limu-ascii 的版本或排版选项语义变化时递增。
pub(crate) const LIMU_ENGINE_VERSION: u32 = 1;
/// mermaid-text `RenderOptions` 的紧凑参数标识；修改参数时递增。
pub(crate) const MERMAID_TEXT_LAYOUT_PARAMS: u32 = 2;
/// limu `layout::Options` / `limu_ascii::Options` 的参数标识。
pub(crate) const LIMU_LAYOUT_PARAMS: u32 = 1;

/// 单张图源码上限：超过后不排队完整排版，保留源码（概览由第 4 部分承接）。
pub(crate) const MAX_LAYOUT_SOURCE_BYTES: usize = 128 * 1024;
/// 单张图输出上限：排版结果超过后视为过预算，保留源码。
pub(crate) const MAX_LAYOUT_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
/// 全局排队上限；运行中的任务串行执行，最多一个。
pub(crate) const MAX_PENDING_JOBS: usize = 16;
/// 几何硬预算。transcript 的 8 MiB 统计另外只按当前引用计价。
pub(crate) const GEOMETRY_BUDGET: usize = 6 * 1024 * 1024;
/// 单张不可缓存预览帧的上限：超过时丢弃新帧、保留上一张成功帧。
///
/// limu 的流式前缀帧不进几何缓存，无法由 `evict_geometry_to` 释放；单帧过大
/// 直接不装入，避免一张帧就吃掉整个独立池。
pub(crate) const MAX_UNCACHED_FRAME_BYTES: usize = 512 * 1024;
/// 全部不可缓存预览帧的合计上限；超过时按最久未访问淘汰预览帧。
///
/// 独立池，不并入 `GEOMETRY_BUDGET` 或 transcript 的 8 MiB：两类内存的释放
/// 路径不同（几何淘汰无法回收不可缓存帧），并入会让淘汰路径跨模块协调。
pub(crate) const UNCACHED_FRAME_BUDGET: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum LayoutKind {
    Preview,
    Final,
    /// 详情面板全图：按键区分引擎/列宽，与聊天内联帧互不串用。
    Full,
}

/// 该帧是否进入共享几何缓存。
///
/// limu 的流式前缀是一次性内容，跨消息几乎不复用；一帧几十 KB 会迅速挤占
/// 6 MiB。预览帧只保留在实例状态里，终稿与详情全图仍进缓存供历史重开与
/// 详情共享。
#[must_use]
pub(crate) fn cacheable(kind: LayoutKind, engine: RenderEngine) -> bool {
    match engine {
        RenderEngine::MermaidText => true,
        RenderEngine::Limu => matches!(kind, LayoutKind::Final | LayoutKind::Full),
    }
}

/// 几何键。`source` 共享 `Arc`，插入与查询不复制整份源码。
#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub(crate) struct LayoutKey {
    pub(crate) kind: LayoutKind,
    pub(crate) engine: RenderEngine,
    pub(crate) source: Arc<String>,
    pub(crate) width: usize,
    engine_version: u32,
    params: u32,
}

impl LayoutKey {
    #[must_use]
    pub(crate) fn new(
        kind: LayoutKind,
        engine: RenderEngine,
        source: Arc<String>,
        width: usize,
    ) -> Self {
        let (engine_version, params) = match engine {
            RenderEngine::MermaidText => (MERMAID_TEXT_ENGINE_VERSION, MERMAID_TEXT_LAYOUT_PARAMS),
            RenderEngine::Limu => (LIMU_ENGINE_VERSION, LIMU_LAYOUT_PARAMS),
        };
        Self {
            kind,
            engine,
            source,
            width,
            engine_version,
            params,
        }
    }
}

#[derive(Debug)]
struct GeometryEntry {
    lines: Arc<Vec<String>>,
    bytes: usize,
    /// 内联裁剪前的总行数；`None` 表示条目本身完整。
    clipped: Option<usize>,
    accessed: u64,
}

/// 进程级几何 LRU。条目按内容键去重；调用方只拿共享 `Arc`。
#[derive(Debug, Default)]
pub(crate) struct GeometryCache {
    entries: HashMap<LayoutKey, GeometryEntry>,
    retained: usize,
    clock: u64,
}

impl GeometryCache {
    #[must_use]
    pub(crate) fn get(&mut self, key: &LayoutKey) -> Option<Arc<Vec<String>>> {
        self.get_with_bytes(key).map(|entry| entry.0)
    }

    /// 命中返回共享行、计价字节与裁剪前总行数：终稿几何可能只保存裁剪后的
    /// 前 20 行，命中时若丢掉 `clipped`，消息区会静默少显示「已截断」提示。
    #[must_use]
    pub(crate) fn get_with_bytes(
        &mut self,
        key: &LayoutKey,
    ) -> Option<(Arc<Vec<String>>, usize, Option<usize>)> {
        self.clock = self.clock.wrapping_add(1);
        let entry = self.entries.get_mut(key)?;
        entry.accessed = self.clock;
        Some((Arc::clone(&entry.lines), entry.bytes, entry.clipped))
    }

    /// 插入一份几何；返回是否为新的排版结果（缓存命中返回 `false`），以及为守住
    /// 预算而淘汰的键。调用方须释放仍引用这些键的实例帧，否则帧会继续持有行分配。
    ///
    /// `clipped` 是内联裁剪前的总行数；`None` 表示 `lines` 已完整。
    #[must_use]
    pub(crate) fn insert(
        &mut self,
        key: LayoutKey,
        lines: Arc<Vec<String>>,
        clipped: Option<usize>,
    ) -> (bool, Vec<LayoutKey>) {
        if self.entries.contains_key(&key) {
            return (false, Vec::new());
        }
        let bytes = geometry_bytes(&lines);
        self.clock = self.clock.wrapping_add(1);
        self.retained = self.retained.saturating_add(bytes);
        self.entries.insert(
            key,
            GeometryEntry {
                lines,
                bytes,
                clipped,
                accessed: self.clock,
            },
        );
        let removed = if self.retained > GEOMETRY_BUDGET {
            self.evict_to(GEOMETRY_BUDGET * 3 / 4)
        } else {
            Vec::new()
        };
        (true, removed)
    }

    #[must_use]
    pub(crate) fn retained_bytes(&self) -> usize {
        self.retained
    }

    /// 淘汰到预算内；返回被移除的键，调用方可据此释放实例帧。
    pub(crate) fn evict_to(&mut self, budget: usize) -> Vec<LayoutKey> {
        let mut removed = Vec::new();
        while self.retained > budget {
            let Some(key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.accessed)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(entry) = self.entries.remove(&key) {
                self.retained = self.retained.saturating_sub(entry.bytes);
                removed.push(key);
            }
        }
        removed
    }
}

#[must_use]
pub(crate) fn geometry_bytes(lines: &[String]) -> usize {
    std::mem::size_of::<Vec<String>>()
        + std::mem::size_of_val(lines)
        + lines.iter().map(String::capacity).sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(text: &str) -> Arc<String> {
        Arc::new(text.to_string())
    }

    #[test]
    fn geometry_key_is_exact_on_source_width_engine_and_params() {
        let base = LayoutKey::new(
            LayoutKind::Final,
            RenderEngine::MermaidText,
            source("graph TD\nA-->B"),
            80,
        );
        assert_eq!(
            base,
            LayoutKey::new(
                LayoutKind::Final,
                RenderEngine::MermaidText,
                source("graph TD\nA-->B"),
                80,
            )
        );
        assert_ne!(
            base,
            LayoutKey::new(
                LayoutKind::Final,
                RenderEngine::MermaidText,
                source("graph TD\nA-->B"),
                40,
            )
        );
        assert_ne!(
            base,
            LayoutKey::new(
                LayoutKind::Final,
                RenderEngine::MermaidText,
                source("graph TD\nA-->C"),
                80,
            )
        );
        assert_ne!(
            base,
            LayoutKey::new(
                LayoutKind::Preview,
                RenderEngine::MermaidText,
                source("graph TD\nA-->B"),
                80,
            )
        );
        assert_ne!(
            base,
            LayoutKey::new(
                LayoutKind::Full,
                RenderEngine::MermaidText,
                source("graph TD\nA-->B"),
                80,
            ),
            "详情全图与聊天终稿各自成键"
        );
        assert_ne!(
            base,
            LayoutKey::new(
                LayoutKind::Final,
                RenderEngine::Limu,
                source("graph TD\nA-->B"),
                80,
            ),
            "同一源码在两个后端各自成键"
        );
    }

    #[test]
    fn only_shared_frame_kinds_are_cacheable_for_limu() {
        assert!(cacheable(LayoutKind::Preview, RenderEngine::MermaidText));
        assert!(cacheable(LayoutKind::Final, RenderEngine::MermaidText));
        assert!(cacheable(LayoutKind::Full, RenderEngine::MermaidText));
        assert!(!cacheable(LayoutKind::Preview, RenderEngine::Limu));
        assert!(cacheable(LayoutKind::Final, RenderEngine::Limu));
        assert!(cacheable(LayoutKind::Full, RenderEngine::Limu));
    }

    #[test]
    fn identical_layouts_are_stored_once_and_evicted_as_a_unit() {
        let mut cache = GeometryCache::default();
        let key = LayoutKey::new(
            LayoutKind::Final,
            RenderEngine::MermaidText,
            source("graph TD\nA-->B"),
            80,
        );
        let lines = Arc::new(vec!["┌───┐".to_string(), "└───┘".to_string()]);
        assert!(cache.insert(key.clone(), Arc::clone(&lines), None).0);
        assert!(!cache.insert(key.clone(), Arc::clone(&lines), None).0);
        assert_eq!(cache.retained_bytes(), geometry_bytes(&lines));
        assert!(cache.get(&key).is_some());
        let removed = cache.evict_to(0);
        assert_eq!(removed, vec![key]);
        assert_eq!(cache.retained_bytes(), 0);
    }

    #[test]
    fn budgeting_during_insert_reports_the_evicted_keys() {
        let mut cache = GeometryCache::default();
        let mut keys = Vec::new();
        for index in 0..5 {
            let key = LayoutKey::new(
                LayoutKind::Final,
                RenderEngine::MermaidText,
                source(&format!("graph TD\nA{index}-->B")),
                80,
            );
            let lines = Arc::new(vec!["x".repeat(512 * 1024); 3]);
            let (inserted, removed) = cache.insert(key.clone(), lines, None);
            assert!(inserted);
            keys.push(key);
            if !removed.is_empty() {
                assert_eq!(removed[0], keys[0], "oldest entry goes first");
            }
        }
        assert!(cache.get(&keys[0]).is_none());
        assert!(cache.get(&keys[4]).is_some());
        assert!(cache.retained_bytes() <= GEOMETRY_BUDGET);
    }
}
