//! 模型契约 re-export（`peri_model::Model` 透传）。
//!
//! ACP 装配面签名（`host/stage_builder.rs` 的 `auxiliary_model` 透传参数，
//! `StageBuildFn` 契约镜像——与 peri-agent 正式 `build_stage_context` /
//! `StageBuildRequest.auxiliary_model` 同型）经本模块引用，避免 ACP 直接
//! 持有 `peri_model::` 路径（依赖门边 3 只拦直接引用）。契约层依赖
//! peri-model 为既有设计（见 `command.rs` 的 `auxiliary_model` 先例）。
//!
//! 随 StageBuildFn 签名改造 / v1 退役时可收敛。

pub use peri_model::prompt_cache::SYSTEM_PROMPT_DYNAMIC_BOUNDARY;
pub use peri_model::Model;
pub use peri_model::ModelCallContext;
pub use peri_model::ModelCallParent;
pub use peri_model::ModelTransportRoute;
pub use peri_model::StopReason;
pub use peri_model::TokenUsage;

/// 模型认证账号引用：1..=128 个 ASCII 字母、数字、下划线或连字符。
/// 不做 trim；调用方必须校验实际传递和保存的引用。
pub fn valid_account_reference(account: &str) -> bool {
    !account.is_empty()
        && account.len() <= 128
        && account
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

#[cfg(test)]
#[path = "model_account_test.rs"]
mod account_tests;
