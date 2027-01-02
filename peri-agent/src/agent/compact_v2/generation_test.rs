//! SummaryBudget 窗口余量自适应回归：32k 收紧、64k 收敛、200k 保持。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use super::generation::{SummaryBudget, SummaryWindow};
use super::CompactConfig;
use crate::error::{AgentError, AgentResult};
use crate::messages::BaseMessage;
use peri_model::{
    ModelCapabilities, ModelMessage, ModelRequest, ModelResponse, ModelStream, StopReason,
    TokenUsage,
};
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
    // 目标两倍为 4,360，小窗口为推理 token 保留 12,288 的请求余量。
    assert_eq!(budget.request_max_tokens(), Some(12_288));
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
    // max(target*2=12,800, reasoning floor 12,288) = 12,800。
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
    assert_eq!(limited.request_max_tokens(), Some(12_288));

    let unconstrained = budget(None, Some(200_000), Some(192_000), 0);
    assert_eq!(unconstrained.target_tokens, 16_000);
    assert_eq!(unconstrained.request_max_tokens(), None);
}

#[test]
fn tiny_headroom_keeps_minimum_summary_target() {
    let budget = budget(Some(32_000), Some(32_000), Some(30_720), 30_720);
    assert_eq!(budget.target_tokens, 512);
    assert_eq!(budget.initial_target_tokens(), 256);
    assert_eq!(budget.request_max_tokens(), Some(12_288));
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

    // 64k/200k 的目标两倍已高于 12,288，保持各自上限。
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

// ─── effort=max 推理余量与恢复循环回归 ─────────────────────────────────────────

const WINDOW_32K: SummaryWindow = SummaryWindow {
    context_window: Some(32_000),
    hard_cap_tokens: Some(30_720),
    fixed_prefix_tokens: 22_000,
};

#[derive(Clone)]
enum ScriptedReply {
    /// 模拟 effort=max：预算需覆盖 reasoning 与实际摘要正文才返回完整摘要。
    Reasoning {
        reasoning_tokens: u32,
        summary_chars: usize,
    },
    /// 按脚本返回指定正文与 stop reason（截断草稿、续写等）。
    Scripted {
        text: String,
        stop_reason: StopReason,
    },
}

struct ReasoningSummaryModel {
    output_limit: Option<u32>,
    replies: Mutex<VecDeque<ScriptedReply>>,
    requests: Mutex<Vec<ModelRequest>>,
    truncated: AtomicUsize,
}

impl ReasoningSummaryModel {
    fn new(output_limit: Option<u32>, replies: impl IntoIterator<Item = ScriptedReply>) -> Self {
        Self {
            output_limit,
            replies: Mutex::new(replies.into_iter().collect()),
            requests: Mutex::new(Vec::new()),
            truncated: AtomicUsize::new(0),
        }
    }

    fn request_limits(&self) -> Vec<Option<u32>> {
        self.requests
            .lock()
            .expect("requests mutex must not be poisoned")
            .iter()
            .map(|request| request.max_tokens)
            .collect()
    }

    fn request_payloads(&self) -> Vec<String> {
        self.requests
            .lock()
            .expect("requests mutex must not be poisoned")
            .iter()
            .map(|request| {
                serde_json::to_string(request)
                    .expect("summary request must serialize for inspection")
            })
            .collect()
    }
}

fn reasoning_summary(summary_chars: usize) -> String {
    const HEAD: &str = "<summary>RECOVERED: work completed; ";
    const TAIL: &str = " continue the task.</summary>";
    let padding = summary_chars.saturating_sub(HEAD.len() + TAIL.len());
    format!("{HEAD}{}{TAIL}", "s".repeat(padding))
}

#[async_trait::async_trait]
impl peri_model::Model for ReasoningSummaryModel {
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
        unreachable!("summary generation tests never stream")
    }

    async fn complete(
        &self,
        request: ModelRequest,
        _: CancellationToken,
    ) -> peri_model::ModelResult<ModelResponse> {
        let max_tokens = request.max_tokens.unwrap_or(u32::MAX);
        self.requests
            .lock()
            .expect("requests mutex must not be poisoned")
            .push(request);
        let reply = self
            .replies
            .lock()
            .expect("replies mutex must not be poisoned")
            .front()
            .cloned()
            .expect("summary model received more requests than scripted replies");
        match reply {
            ScriptedReply::Reasoning {
                reasoning_tokens,
                summary_chars,
            } => {
                let summary_tokens = u32::try_from(summary_chars.div_ceil(4)).unwrap_or(u32::MAX);
                let required = reasoning_tokens.saturating_add(summary_tokens);
                if max_tokens < required {
                    self.truncated.fetch_add(1, Ordering::SeqCst);
                    return ModelResponse::try_new(
                        ModelMessage::assistant_text(""),
                        StopReason::MaxTokens,
                        Some(TokenUsage {
                            input_tokens: 1_000,
                            output_tokens: max_tokens,
                            cache_creation_input_tokens: None,
                            cache_read_input_tokens: None,
                        }),
                        None,
                    );
                }
                self.replies
                    .lock()
                    .expect("replies mutex must not be poisoned")
                    .pop_front();
                ModelResponse::try_new(
                    ModelMessage::assistant_text(reasoning_summary(summary_chars)),
                    StopReason::EndTurn,
                    Some(TokenUsage {
                        input_tokens: 1_000,
                        output_tokens: required,
                        cache_creation_input_tokens: None,
                        cache_read_input_tokens: None,
                    }),
                    None,
                )
            }
            ScriptedReply::Scripted { text, stop_reason } => {
                self.replies
                    .lock()
                    .expect("replies mutex must not be poisoned")
                    .pop_front();
                ModelResponse::try_new(
                    ModelMessage::assistant_text(text),
                    stop_reason,
                    Some(TokenUsage {
                        input_tokens: 1_000,
                        output_tokens: 1,
                        cache_creation_input_tokens: None,
                        cache_read_input_tokens: None,
                    }),
                    None,
                )
            }
        }
    }
}

fn summary_segment() -> Vec<BaseMessage> {
    vec![
        BaseMessage::human("old task"),
        BaseMessage::ai("p".repeat(16_000)),
    ]
}

async fn generate_with(
    model: &ReasoningSummaryModel,
    window: SummaryWindow,
) -> AgentResult<String> {
    super::generation::generate(summary_segment(), model, &CompactConfig::default(), window).await
}

#[tokio::test]
async fn multi_turn_summary_prompt_carries_accumulated_edits_with_unchanged_budgets() {
    let windows = [
        (WINDOW_32K, 1_090u32, Some(12_288u32)),
        (
            SummaryWindow {
                context_window: Some(64_000),
                hard_cap_tokens: Some(61_440),
                fixed_prefix_tokens: 21_967,
            },
            3_200,
            Some(12_800),
        ),
        (
            SummaryWindow {
                context_window: Some(200_000),
                hard_cap_tokens: Some(192_000),
                fixed_prefix_tokens: 21_967,
            },
            8_000,
            Some(32_000),
        ),
    ];
    for (window, initial_target, max_tokens) in windows {
        let segment = vec![
            BaseMessage::human("previous task"),
            BaseMessage::ai("p".repeat(100_000)),
            super::generation::build_summary_message(
                "<summary>previous compaction: modified src/a.rs; pending edit src/b.rs old_string snippet.</summary>",
                crate::messages::MessageId::new(),
            ),
            BaseMessage::human("continue the pending edit"),
        ];
        let model = ReasoningSummaryModel::new(
            Some(32_000),
            [ScriptedReply::Scripted {
                text: "<summary>new summary</summary>".to_owned(),
                stop_reason: StopReason::EndTurn,
            }],
        );
        let summary =
            super::generation::generate(segment, &model, &CompactConfig::default(), window)
                .await
                .expect("summary generation must complete");
        assert!(summary.contains("new summary"));
        assert_eq!(model.request_limits(), vec![max_tokens]);
        let payload = &model.request_payloads()[0];
        assert!(payload.contains(&format!("Target at most {initial_target} output tokens")));
        assert!(payload.contains("cumulative modified-files list"));
        assert!(payload.contains("verbatim `old_string` excerpt"));
        assert!(payload.contains("pending-edit verbatim snippet"));
        assert!(payload.contains("previous compaction: modified src/a.rs"));
        assert!(payload.contains("continue the pending edit"));
    }
}

#[test]
fn summary_request_ceiling_uses_12288_floor_and_preserves_larger_windows() {
    let thirty_two = budget(Some(32_000), Some(32_000), Some(30_720), 21_967);
    assert_eq!(thirty_two.target_tokens, 2_188);
    assert_eq!(thirty_two.request_max_tokens(), Some(12_288));
    assert!(
        thirty_two.request_max_tokens().unwrap() <= 32_000 / 2,
        "32k request ceiling must stay within half the window"
    );

    let sixty_four = budget(Some(32_000), Some(64_000), Some(61_440), 21_967);
    assert_eq!(sixty_four.target_tokens, 6_400);
    assert_eq!(sixty_four.request_max_tokens(), Some(12_800));

    let two_hundred = budget(Some(32_000), Some(200_000), Some(192_000), 21_967);
    assert_eq!(two_hundred.target_tokens, 16_000);
    assert_eq!(two_hundred.request_max_tokens(), Some(32_000));
}

#[tokio::test]
async fn effort_max_reasoning_closes_32k_summary_in_one_request() {
    // E2E7 32k：target 2,180、首轮 1,090；effort=max 推理 8k–10.8k 后仍产出约 1.3k 摘要。
    for reasoning_tokens in [8_000u32, 10_000, 10_800] {
        let model = ReasoningSummaryModel::new(
            Some(32_000),
            [ScriptedReply::Reasoning {
                reasoning_tokens,
                summary_chars: 5_270,
            }],
        );
        let summary = generate_with(&model, WINDOW_32K)
            .await
            .expect("12,288 request ceiling must cover effort=max reasoning plus summary");
        assert!(summary.contains("RECOVERED: work completed;"));
        assert_eq!(model.truncated.load(Ordering::SeqCst), 0);
        assert_eq!(model.request_limits(), vec![Some(12_288)]);
        let required = u64::from(reasoning_tokens) + 5_270u64.div_ceil(4);
        assert!(
            required > 8_192 && required <= 12_288,
            "required={required} must need the raised floor without exceeding it"
        );
    }
}

#[tokio::test]
async fn short_reasoning_summary_still_completes_in_one_request() {
    let model = ReasoningSummaryModel::new(
        Some(32_000),
        [ScriptedReply::Reasoning {
            reasoning_tokens: 500,
            summary_chars: 5_270,
        }],
    );
    let summary = generate_with(&model, WINDOW_32K)
        .await
        .expect("short reasoning summary must still complete directly");
    assert!(summary.contains("RECOVERED: work completed;"));
    assert_eq!(model.truncated.load(Ordering::SeqCst), 0);
    assert_eq!(model.request_limits(), vec![Some(12_288)]);
}

#[tokio::test]
async fn summary_recovery_loop_keeps_request_ceiling_and_bounds_requests() {
    let model = ReasoningSummaryModel::new(
        Some(32_000),
        [
            ScriptedReply::Scripted {
                text: "<summary>PARTIAL draft".to_owned(),
                stop_reason: StopReason::MaxTokens,
            },
            ScriptedReply::Scripted {
                text: " continued</summary>".to_owned(),
                stop_reason: StopReason::EndTurn,
            },
        ],
    );
    let summary = generate_with(&model, WINDOW_32K)
        .await
        .expect("truncated draft must recover within the bounded loop");
    assert!(summary.contains("PARTIAL draft continued"));
    assert_eq!(model.request_limits(), vec![Some(12_288), Some(12_288)]);
    let payloads = model.request_payloads();
    assert_eq!(payloads.len(), 2);
    assert!(
        payloads[1].contains("cut off"),
        "second request must keep the recovery prompt"
    );

    let exhausted = ReasoningSummaryModel::new(
        Some(32_000),
        [
            ScriptedReply::Scripted {
                text: "<summary>part 1".to_owned(),
                stop_reason: StopReason::MaxTokens,
            },
            ScriptedReply::Scripted {
                text: " part 2".to_owned(),
                stop_reason: StopReason::MaxTokens,
            },
            ScriptedReply::Scripted {
                text: " part 3".to_owned(),
                stop_reason: StopReason::MaxTokens,
            },
        ],
    );
    let error = generate_with(&exhausted, WINDOW_32K)
        .await
        .expect_err("exhausted recovery must fail boundedly");
    assert!(matches!(
        error,
        AgentError::CompactRecoveryExhausted { attempts: 3, .. }
    ));
    assert_eq!(
        exhausted.request_limits(),
        vec![Some(12_288), Some(12_288), Some(12_288)]
    );
}
