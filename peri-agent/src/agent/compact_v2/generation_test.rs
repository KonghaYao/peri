//! SummaryBudget 窗口余量自适应回归：32k 收紧、64k 收敛、200k 保持。

use super::generation::{SummaryBudget, SummaryWindow};
use super::CompactConfig;
use crate::error::AgentError;
use peri_model::{ModelCapabilities, ModelRequest, ModelResponse, ModelStream};
use tokio_util::sync::CancellationToken;

struct BudgetModel {
    output_limit: Option<u32>,
}

#[async_trait::async_trait]
impl peri_model::Model for BudgetModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }

    fn output_token_limit(&self) -> Option<u32> {
        self.output_limit
    }

    async fn stream(
        &self,
        _: ModelRequest,
        _: CancellationToken,
    ) -> peri_model::ModelResult<ModelStream> {
        unreachable!("summary budget tests never stream")
    }

    async fn complete(
        &self,
        _: ModelRequest,
        _: CancellationToken,
    ) -> peri_model::ModelResult<ModelResponse> {
        unreachable!("summary budget tests never complete")
    }
}

fn budget(
    output_limit: Option<u32>,
    context_window: Option<u32>,
    hard_cap: Option<u64>,
    fixed: u64,
) -> SummaryBudget {
    let model = BudgetModel { output_limit };
    SummaryBudget::resolve(
        &model,
        &CompactConfig::default(),
        SummaryWindow {
            context_window,
            hard_cap_tokens: hard_cap,
            fixed_prefix_tokens: fixed,
        },
    )
    .expect("valid summary budget")
}

#[test]
fn thirty_two_k_window_bounds_summary_target_and_request_limit() {
    let budget = budget(Some(32_000), Some(32_000), Some(30_720), 22_000);
    // 硬顶 30,720 减固定前缀 22,000 的余量 8,720 取四分之一。
    assert_eq!(budget.target_tokens, 2_180);
    assert_eq!(budget.initial_target_tokens(), 1_090);
    assert_eq!(budget.regeneration_target_tokens(), 545);
    // 目标两倍为 4,360，小窗口为推理 token 保留 8,192 的请求余量。
    assert_eq!(budget.request_max_tokens(), Some(8_192));
    assert!(budget.request_max_tokens().unwrap() > budget.target_tokens * 2);
    assert!(budget.request_max_tokens().unwrap() < 32_000);
}

#[test]
fn sixty_four_k_window_bounds_summary_target_below_provider_limit() {
    let budget = budget(Some(32_000), Some(64_000), Some(61_440), 22_000);
    // headroom = 61,440 - 22,000 = 39,440；自适应 9,860，但窗口 1/10 收紧到 6,400。
    assert_eq!(budget.target_tokens, 6_400);
    assert_eq!(budget.initial_target_tokens(), 3_200);
    assert_eq!(budget.regeneration_target_tokens(), 1_600);
    // max(target*2=12,800, reasoning floor 8,192) = 12,800。
    assert_eq!(budget.request_max_tokens(), Some(12_800));
    assert!(budget.target_tokens <= 64_000 / 10);
}

#[test]
fn two_hundred_k_window_keeps_configured_target_and_provider_limit() {
    for fixed in [0u64, 22_000] {
        let budget = budget(Some(32_000), Some(200_000), Some(192_000), fixed);
        assert_eq!(budget.target_tokens, 16_000);
        assert_eq!(budget.initial_target_tokens(), 8_000);
        assert_eq!(budget.regeneration_target_tokens(), 4_000);
        assert_eq!(budget.request_max_tokens(), Some(32_000));
    }
}

#[test]
fn hard_cap_falls_back_to_window_output_reserve_when_absent() {
    let budget = budget(Some(32_000), Some(32_000), None, 22_000);
    assert_eq!(budget.target_tokens, 2_180);
}

#[test]
fn undeclared_output_limit_only_sets_request_ceiling_when_window_shrinks_target() {
    let limited = budget(None, Some(32_000), Some(30_720), 22_000);
    assert_eq!(limited.target_tokens, 2_180);
    assert_eq!(limited.request_max_tokens(), Some(8_192));

    let unconstrained = budget(None, Some(200_000), Some(192_000), 0);
    assert_eq!(unconstrained.target_tokens, 16_000);
    assert_eq!(unconstrained.request_max_tokens(), None);
}

#[test]
fn tiny_headroom_keeps_minimum_summary_target() {
    let budget = budget(Some(32_000), Some(32_000), Some(30_720), 30_720);
    assert_eq!(budget.target_tokens, 512);
    assert_eq!(budget.initial_target_tokens(), 256);
    assert_eq!(budget.request_max_tokens(), Some(8_192));
}

#[test]
fn reasoning_floor_respects_window_half_and_provider_limit() {
    // 极小窗口下推理余量不超过窗口一半，避免请求输出上限反超模型窗口。
    let small = budget(Some(32_000), Some(8_000), Some(7_680), 6_000);
    assert_eq!(small.target_tokens, 512);
    assert_eq!(small.request_max_tokens(), Some(4_000));

    // provider 已解析输出上限低于推理余量时仍以 provider 上限为准。
    let capped = budget(Some(4_096), Some(32_000), Some(30_720), 22_000);
    assert_eq!(capped.target_tokens, 2_180);
    assert_eq!(capped.request_max_tokens(), Some(4_096));

    // 64k/200k 的目标两倍已高于 8,192，保持各自上限。
    let sixty_four = budget(Some(32_000), Some(64_000), Some(61_440), 22_000);
    assert_eq!(sixty_four.target_tokens, 6_400);
    assert_eq!(sixty_four.request_max_tokens(), Some(12_800));
    let two_hundred = budget(Some(32_000), Some(200_000), Some(192_000), 22_000);
    assert_eq!(two_hundred.request_max_tokens(), Some(32_000));
}

#[test]
fn provider_output_limit_still_caps_target_below_window_bound() {
    let budget = budget(Some(1_024), Some(32_000), Some(30_720), 22_000);
    assert_eq!(budget.target_tokens, 1_024);
    assert_eq!(budget.request_max_tokens(), Some(1_024));
}

#[test]
fn invalid_summary_budget_config_is_rejected() {
    let model = BudgetModel {
        output_limit: Some(32_000),
    };
    let config = CompactConfig {
        summary_max_tokens: 0,
        ..CompactConfig::default()
    };
    assert!(matches!(
        SummaryBudget::resolve(&model, &config, SummaryWindow::default()),
        Err(AgentError::CompactSummaryBudgetInvalid { .. })
    ));

    let config = CompactConfig {
        summary_max_requests: 0,
        ..CompactConfig::default()
    };
    assert!(matches!(
        SummaryBudget::resolve(
            &model,
            &config,
            SummaryWindow {
                context_window: Some(32_000),
                ..Default::default()
            },
        ),
        Err(AgentError::CompactSummaryBudgetInvalid { .. })
    ));

    let model = BudgetModel {
        output_limit: Some(0),
    };
    assert!(matches!(
        SummaryBudget::resolve(&model, &CompactConfig::default(), SummaryWindow::default()),
        Err(AgentError::CompactSummaryBudgetInvalid { .. })
    ));
}
