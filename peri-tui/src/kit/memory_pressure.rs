//! TUI 内存占用压力档位（composer footer 与 Status 面板共用）。
//!
//! 阈值只在这里维护一份：< 100MB 正常；100MB ≤ mem < 200MB 警告（黄）；
//! ≥ 200MB 严重（红）。调用方只负责把 [`MemoryPressure`] 映射到各自的视觉
//! 层级——composer footer 正常态用 muted、Status 面板用 primary，超阈值时
//! 统一取 `semantic.status.{warning,error}`。

/// 内存占用压力档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemoryPressure {
    /// < 100MB：正常态。
    Normal,
    /// 100MB ≤ mem < 200MB：黄色警告。
    Warning,
    /// ≥ 200MB：红色。
    Critical,
}

/// 按内存占用（MB）判定压力档位；边界值归入更高档位。
pub(crate) fn memory_pressure(memory_mb: u64) -> MemoryPressure {
    if memory_mb >= 200 {
        MemoryPressure::Critical
    } else if memory_mb >= 100 {
        MemoryPressure::Warning
    } else {
        MemoryPressure::Normal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_pressure_threshold_boundaries() {
        for (memory_mb, expected) in [
            (0, MemoryPressure::Normal),
            (99, MemoryPressure::Normal),
            (100, MemoryPressure::Warning),
            (199, MemoryPressure::Warning),
            (200, MemoryPressure::Critical),
            (201, MemoryPressure::Critical),
        ] {
            assert_eq!(
                memory_pressure(memory_mb),
                expected,
                "memory_pressure({memory_mb}MB)"
            );
        }
    }
}
