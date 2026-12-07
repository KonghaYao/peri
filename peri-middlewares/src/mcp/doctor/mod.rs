//! MCP Doctor（Phase 1）：依赖分析、静态/主动诊断、启动准入跳过（设计 §9）。
//!
//! - 静态默认：零网络、无子进程 spawn、不写 settings。
//! - 主动诊断：仅用户选定实例；可受控探测并回收；不调用业务工具；不自动启动 disabled。
//! - 普通实例缺必需依赖 → 跳过启动（不写 `disabled`）；`system_mcp` 保持原契约。

mod admission;
mod deep;
mod deps;
mod static_diag;
mod tree;

pub use admission::{admission_decision, ordinary_skip_reason, AdmissionDecision};
pub use deep::{
    diagnose_deep, diagnose_static_process_env, DeepProbe, DeepProbeOutcome, ObservingDeepProbe,
    PoolDeepProbe,
};
pub use deps::{
    analyze_dependencies, discover_node_npx, extract_template_vars, scope_from_source,
    AnalyzedDependency, DependencyAnalysis, EnvPresence, HttpStructureCheck, MapEnv, ProcessEnv,
    RuntimeDiscoverability, TemplateRefKind,
};
pub use static_diag::{diagnose_instance_static, diagnose_static};
pub use tree::{
    DiagnosticMode, DiagnosticNode, DiagnosticReport, DiagnosticScope, DiagnosticStatus,
};

#[cfg(test)]
#[path = "doctor_test.rs"]
mod doctor_test;
