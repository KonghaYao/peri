//! The executor receives only the frozen segment, never a live history writer.
use peri_model::{ModelMessage, ModelRequest};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use super::summary::{self, SummaryRecoveryReason, SummaryStep};
use super::CompactConfig;
use crate::agent::model_bridge::AgentModelBridge;
use crate::error::{AgentError, AgentResult};
use crate::messages::{BaseMessage, MessageId};

/// 摘要预算所处窗口的固定边界。
///
/// `context_window` 与 `hard_cap_tokens` 来自会话上下文预算（硬顶即窗口扣除输出
/// 预留后的输入上限），`fixed_prefix_tokens` 是本轮不可压缩的固定前缀估算
/// （含 pin 阶段绑定的动态 system 补差）。无窗口信息时保持配置上限。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SummaryWindow {
    pub(crate) context_window: Option<u32>,
    pub(crate) hard_cap_tokens: Option<u64>,
    pub(crate) fixed_prefix_tokens: u64,
}

/// 摘要长度目标的最小值：余量极小时仍给出可用的最小目标，避免被压成零。
const MIN_SUMMARY_TARGET_TOKENS: u64 = 512;

/// 摘要请求输出上限的最小推理余量：小窗口把长度目标压到约 2k 后，目标两倍
/// 不足以覆盖带思考/推理模型的 reasoning token，会先耗尽配额导致空正文。
const MIN_REQUEST_MAX_TOKENS: u32 = 8_192;

impl SummaryWindow {
    /// 按硬顶余量收紧摘要长度目标。
    ///
    /// 目标取「硬顶 - 固定前缀」余量的四分之一：32k 窗口、固定前缀 22k 时目标
    /// 约 2.2k，压后估算约 24k（≤78%）并保留 6k+ 工作余量；200k 窗口下余量
    /// 远大于 16k 目标，保持 `summary_max_tokens` 不变。
    pub(super) fn summary_target_tokens(self, configured: u32) -> u32 {
        let Some(window) = self.context_window.filter(|window| *window > 0) else {
            return configured;
        };
        let window = u64::from(window);
        let hard_cap = self
            .hard_cap_tokens
            .unwrap_or_else(|| window.saturating_sub(window / 25));
        let headroom = hard_cap.saturating_sub(self.fixed_prefix_tokens);
        let bound = (headroom / 4).max(MIN_SUMMARY_TARGET_TOKENS);
        u32::try_from(u64::from(configured).min(bound).max(1)).unwrap_or(u32::MAX)
    }
}

pub(crate) async fn generate(
    segment: Vec<BaseMessage>,
    llm: &dyn peri_model::Model,
    config: &CompactConfig,
    window: SummaryWindow,
) -> AgentResult<String> {
    let mut budget = SummaryBudget::resolve(llm, config, window)?;
    let active = summary::merged_skill_names(
        peri_acp_types::compact::extract_skill_names(&segment),
        peri_acp_types::compact::extract_skill_tool_names(&segment),
    );
    let history_tokens = crate::agent::token::estimate_request_tokens(&segment, &[]);
    budget.target_tokens = budget
        .target_tokens
        .min(u32::try_from(history_tokens).unwrap_or(u32::MAX));
    let mut messages = vec![ModelMessage::system_text(SUMMARY_SYSTEM_PROMPT),
        ModelMessage::user_text("Summarize the following conversation history into a handoff summary. It will replace the compressed history; the retained tail stays unchanged.")];
    messages.extend(AgentModelBridge::convert_messages(&segment)?);
    drop(segment);
    let text = complete_summary(
        llm,
        messages,
        history_tokens,
        budget,
        RecoveryConversation::default(),
    )
    .await?;
    Ok(summary::ensure_skill_recovery(text, &active, &[]))
}

/// Async Compact 摘要 system prompt
pub(super) const SUMMARY_SYSTEM_PROMPT: &str =
    include_str!("descriptions/summary_system_prompt.md");

/// Async Compact user prompt 模板
pub(super) const SUMMARY_USER_PROMPT: &str = include_str!("descriptions/summary_user_prompt.md");

/// 摘要恢复提示：从已有正文末尾续写，只输出缺失部分。
pub(super) const SUMMARY_RECOVERY_PROMPT: &str = "Your summary was cut off. Continue exactly from the end of your previous text, \
including any unfinished word or tag. Output only the missing remainder; do not restart, repeat earlier sections, or add \
analysis. Prioritize the essential facts that are still missing — the active request and its constraints, recovery \
resources (skills whose bodies were archived and must be reloaded, plus any contract-vs-actual deviation), work status, \
and the next step — instead of only closing tags. Do not call tools.";

/// 最后一次生成的提示：补齐必要内容并在预算内简短收尾。
pub(super) const SUMMARY_FINAL_PROMPT: &str = "Your summary is still incomplete. Continue exactly from the end of your previous text \
and output only the missing remainder; do not restart or repeat earlier sections. This is your final response: finish \
the remaining essential facts — the active request and constraints, recovery resources (skills whose bodies were \
archived and must be reloaded, plus any contract-vs-actual deviation), work status, and the next step — concisely within \
the output budget and close </summary>. There will be no further continuation. Do not call tools.";

/// 从未取得正文时的重新生成提示（替换原摘要指令，目标已减半）。
pub(super) const SUMMARY_REGENERATION_PROMPT: &str = "Your previous response contained no usable summary text. Respond now with a \
complete summary: output only <summary>...</summary>, with no analysis or preamble. Finish every priority section from \
the instructions above and close the summary within the reduced target. Do not call tools.";

/// Async Compact 派生请求的输出预算与恢复次数预算（H6）。
///
/// 输出预算的单一来源是**当前模型已解析的单次输出上限**（`Model::output_token_limit`），
/// 不是 `summary_max_tokens`：后者是长度目标上限，只影响提示词里的目标字数，
/// 并受有效输出预算与窗口硬顶余量约束。恢复次数由 `summary_max_requests` 限定，
/// 首轮与所有恢复共用同一个计数器。
pub(super) struct SummaryBudget {
    /// 模型已解析的单次输出上限；`None` = provider 未声明，请求沿用 provider 默认。
    pub(super) output_limit: Option<u32>,
    /// 提示词中声明的长度目标（受有效输出预算与窗口硬顶余量约束）。
    pub(super) target_tokens: u32,
    /// 单次压缩 内允许的逻辑摘要生成次数（首轮 + 恢复），恒 ≥ 1。
    pub(super) max_requests: u32,
    /// 窗口余量是否收紧了长度目标；未声明输出上限的 provider 仅在收紧时写入请求上界。
    window_limited: bool,
    /// 窗口收紧目标时为推理 token 保留的请求输出下限（不超过窗口一半）。
    reasoning_floor: u32,
}

impl SummaryBudget {
    pub(super) fn resolve(
        llm: &dyn peri_model::Model,
        config: &CompactConfig,
        window: SummaryWindow,
    ) -> AgentResult<Self> {
        if config.summary_max_tokens == 0 {
            // 零值不是「不限」：既不能成为长度目标，也不允许被代填成任意常量。
            return Err(AgentError::CompactSummaryBudgetInvalid {
                reason: "summary_max_tokens must be greater than zero",
            });
        }
        if config.summary_max_requests == 0 {
            // 零值不是「不限」：没有逻辑生成次数的请求预算，就不是可执行的配置。
            return Err(AgentError::CompactSummaryBudgetInvalid {
                reason: "summary_max_requests must be at least 1",
            });
        }
        let output_limit = match llm.output_token_limit() {
            Some(0) => {
                return Err(AgentError::CompactSummaryBudgetInvalid {
                    reason: "resolved model output limit is zero",
                });
            }
            limit => limit,
        };
        let configured = output_limit.map_or(config.summary_max_tokens, |limit| {
            config.summary_max_tokens.min(limit)
        });
        let target_tokens = window.summary_target_tokens(configured);
        let reasoning_floor = match window.context_window.filter(|window| *window > 0) {
            Some(context_window) => MIN_REQUEST_MAX_TOKENS.min(context_window / 2).max(1),
            None => MIN_REQUEST_MAX_TOKENS,
        };
        Ok(Self {
            output_limit,
            target_tokens,
            max_requests: config.summary_max_requests,
            window_limited: target_tokens < configured,
            reasoning_floor,
        })
    }

    /// 首轮提示词声明的长度目标：给模型输出留余量。
    pub(super) fn initial_target_tokens(&self) -> u32 {
        (self.target_tokens / 2).max(1)
    }

    /// 无正文重新生成时声明的长度目标：在首轮目标上再减半，且不触碰 provider 上限。
    pub(super) fn regeneration_target_tokens(&self) -> u32 {
        (self.initial_target_tokens() / 2).max(1)
    }

    /// 单次摘要请求的输出上限：目标的两倍；窗口收紧目标时至少保留 8,192 的
    /// 推理余量，再受 provider 已解析上限与窗口一半约束。
    ///
    /// 32k 窗口 target≈2.2k 时上界为 8,192，让 3–4k 推理加 1–2k 摘要仍能闭合；
    /// 64k target=9,860 时保持 19,720；200k 窗口 target=16,000、provider 上限
    /// 32,000 时保持 32,000。未声明输出上限的 provider 只有在窗口余量收紧目标
    /// 时才写入上界，其余沿用 provider 默认。
    pub(super) fn request_max_tokens(&self) -> Option<u32> {
        let ceiling = self.target_tokens.saturating_mul(2).max(1);
        let ceiling = if self.window_limited {
            ceiling.max(self.reasoning_floor)
        } else {
            ceiling
        };
        match self.output_limit {
            Some(limit) => Some(limit.min(ceiling)),
            None if self.window_limited => Some(ceiling),
            None => None,
        }
    }

    /// 把有效预算应用到请求上：输出上限受目标与 provider 解析上限共同约束。
    pub(super) fn apply(&self, request: ModelRequest) -> ModelRequest {
        match self.request_max_tokens() {
            Some(limit) => request.with_max_tokens(limit),
            None => request,
        }
    }
}

/// 一次压缩 的临时摘要恢复对话（原始请求 + 已生成片段 + 恢复提示）。
///
/// 恢复对话始终以 user 提示结尾；回填的片段只出现一次，避免同时加入
/// 「合并全文」和同一批历史片段而重复计算。连续的同角色消息合并到尾部
/// user 提示里，保持 provider 要求的 user/assistant 交替。
#[derive(Default)]
pub(super) struct RecoveryConversation {
    /// 除原始请求外的恢复对话消息。
    pub(super) messages: Vec<ModelMessage>,
    /// 按顺序累计的可回填片段；拼接时不插入分隔符。
    pub(super) chunks: String,
}

impl RecoveryConversation {
    /// 追加本轮提示；尾部已是 user 时并入同一条消息。
    pub(super) fn push_prompt(&mut self, prompt: &str) {
        if let Some(ModelMessage::User { content }) = self.messages.last_mut() {
            content.push(peri_model::ContentBlock::text(prompt));
            return;
        }
        self.messages.push(ModelMessage::user_text(prompt));
    }

    /// 用新提示替换尾部提示（无正文重新生成时改写目标，不注入空 assistant）。
    pub(super) fn replace_prompt(&mut self, prompt: &str) {
        if matches!(self.messages.last(), Some(ModelMessage::User { .. })) {
            self.messages.pop();
        }
        self.messages.push(ModelMessage::user_text(prompt));
    }

    /// 回填已生成的 assistant 正文片段。
    pub(super) fn push_chunk(&mut self, chunk: &str) {
        self.chunks.push_str(chunk);
        self.messages.push(ModelMessage::assistant_text(chunk));
    }

    /// 构造本次派生请求：原始请求 + 恢复对话。
    pub(super) fn request(&self, prefix: &[ModelMessage]) -> ModelRequest {
        let mut messages = prefix.to_vec();
        messages.extend(self.messages.iter().cloned());
        ModelRequest::new(messages)
    }

    /// 已有草稿的字节长度；没有 tokenizer 估算时只作为诊断量，不冒充 tokens。
    pub(super) fn draft_bytes(&self) -> usize {
        self.chunks.len()
    }
}

/// 有界恢复循环：每项异步任务只允许 `summary_max_requests` 次逻辑生成。
///
/// 取消、配置错误、provider 重试耗尽与持久化失败都不在这里重开预算。
/// 这里不做「请求装不下就拒绝发送」的前置拦截：摘要请求的输入是历史本身，
/// 装不下时正确的做法是发出请求并由 provider / 截断驱动恢复循环续写，而不是
/// 在 compaction 最需要的时刻拒绝压缩（拒绝会让高压 turn 直接终止）。
pub(super) async fn complete_summary(
    llm: &dyn peri_model::Model,
    mut prefix: Vec<ModelMessage>,
    mut history_tokens: u64,
    budget: SummaryBudget,
    mut conversation: RecoveryConversation,
) -> AgentResult<String> {
    // 历史长度沿用 Reason 侧的同一 chars/4 估算；恢复片段与提示逐次计入。
    let mut request_index = 0u32;
    let mut empty_regeneration_used = false;
    let mut last_reason: Option<SummaryRecoveryReason> = None;

    loop {
        if request_index >= budget.max_requests {
            // 绝不发起第 N+1 次逻辑生成。
            let error = AgentError::CompactRecoveryExhausted {
                attempts: request_index,
                last_reason: last_reason.unwrap_or(SummaryRecoveryReason::EmptyResponse),
            };
            warn!(
                attempts = request_index,
                max_requests = budget.max_requests,
                recovery_reason = ?last_reason,
                draft_bytes = conversation.draft_bytes(),
                "Async Compact summary recovery exhausted; the original history is unchanged"
            );
            return Err(error);
        }
        let is_final_request = request_index + 1 == budget.max_requests;
        if request_index == 0 {
            conversation.push_prompt(&summary_instruction(budget.initial_target_tokens()));
        } else if conversation.chunks.is_empty() {
            // 从未取得可用正文：只允许一次重新生成，目标减半，不注入空 assistant。
            conversation.replace_prompt(&regeneration_instruction(
                budget.regeneration_target_tokens(),
            ));
        } else if is_final_request {
            conversation.push_prompt(SUMMARY_FINAL_PROMPT);
        } else {
            conversation.push_prompt(SUMMARY_RECOVERY_PROMPT);
        }
        let next_index = request_index + 1;
        let (response, estimated_input_tokens) = loop {
            let estimated =
                history_tokens.saturating_add(estimate_dialog_tokens(&conversation.messages));
            let request = budget.apply(conversation.request(&prefix));
            tokio::task::yield_now().await;
            match llm.complete(request, CancellationToken::new()).await {
                Ok(response) => {
                    request_index = next_index;
                    break (response, estimated);
                }
                Err(error) if is_context_window_error(&error) && prefix.len() > 2 => {
                    let removed = prefix.remove(2);
                    history_tokens = history_tokens
                        .saturating_sub(estimate_dialog_tokens(std::slice::from_ref(&removed)));
                    warn!(
                        remaining_messages = prefix.len().saturating_sub(2),
                        "Async Compact summary request exceeded the context window; trimmed the oldest history item"
                    );
                }
                Err(error) if is_context_window_error(&error) => {
                    warn!(
                        "Async Compact summary request exceeds the model context window with no history left to trim; returning the provider error"
                    );
                    return Err(crate::agent::model_bridge::map_model_error(error));
                }
                Err(error) => return Err(crate::agent::model_bridge::map_model_error(error)),
            }
        };
        debug!(
            request_index,
            max_requests = budget.max_requests,
            stop_reason = ?response.stop_reason(),
            input_tokens_estimate = estimated_input_tokens,
            output_tokens = response.usage().map(|usage| usage.output_tokens),
            draft_bytes = conversation.draft_bytes(),
            "Async Compact summary request completed"
        );
        match summary::classify_summary_step(&response, &conversation.chunks)? {
            SummaryStep::Complete(text) => {
                info!(
                    request_index,
                    max_requests = budget.max_requests,
                    recovered = request_index > 1,
                    "Async Compact summary completed"
                );
                return Ok(text);
            }
            SummaryStep::Draft { chunk, reason } => {
                // 截断/未闭合是恢复分支，不是 session fatal error。
                warn!(
                    request_index,
                    max_requests = budget.max_requests,
                    recovery_reason = %reason,
                    stop_reason = ?response.stop_reason(),
                    output_tokens = response.usage().map(|usage| usage.output_tokens),
                    draft_bytes = conversation.draft_bytes(),
                    "Async Compact summary is incomplete; continuing within the same job"
                );
                last_reason = Some(reason);
                conversation.push_chunk(&chunk);
            }
            SummaryStep::Empty { reason } => {
                warn!(
                    request_index,
                    max_requests = budget.max_requests,
                    recovery_reason = %reason,
                    stop_reason = ?response.stop_reason(),
                    previous_draft_bytes = conversation.draft_bytes(),
                    "Async Compact summary response has no usable text"
                );
                if conversation.chunks.trim().is_empty() {
                    if empty_regeneration_used {
                        // 重新生成后仍无正文：提前结束，避免用光预算空转。
                        return Err(AgentError::CompactRecoveryExhausted {
                            attempts: request_index,
                            last_reason: reason,
                        });
                    }
                    empty_regeneration_used = true;
                }
                last_reason = Some(reason);
            }
        }
    }
}

/// 摘要指令：模板 + 本次声明的长度目标。
pub(super) fn summary_instruction(target_tokens: u32) -> String {
    SUMMARY_USER_PROMPT.replace("{summary_target_tokens}", &target_tokens.to_string())
}

fn is_context_window_error(error: &peri_model::ModelError) -> bool {
    if error.http_status_code() == Some(413) {
        return true;
    }
    let text = error.to_string().to_ascii_lowercase();
    [
        "context_length",
        "context length",
        "context window",
        "context_window",
        "maximum context",
        "prompt is too long",
        "too many tokens",
        "tokens exceeds",
        "input is too long",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// 重新生成指令：原指令（目标减半）+ 明确要求只输出摘要正文。
pub(super) fn regeneration_instruction(target_tokens: u32) -> String {
    format!(
        "{}\n\n{}",
        summary_instruction(target_tokens),
        SUMMARY_REGENERATION_PROMPT
    )
}

/// 恢复对话的输入估算：与 `crate::agent::token` 共用 chars/4 启发式。
///
/// 只统计会发给模型的正文（隐藏思考不进入派生请求）；这是近似值，不冒充 usage。
pub(super) fn estimate_dialog_tokens(messages: &[ModelMessage]) -> u64 {
    let chars: u64 = messages
        .iter()
        .map(|message| match message {
            ModelMessage::System { content }
            | ModelMessage::User { content }
            | ModelMessage::Assistant { content, .. } => content
                .iter()
                .map(estimate_content_chars)
                .fold(0u64, u64::saturating_add),
            ModelMessage::ToolResult { result } => result
                .content
                .iter()
                .map(estimate_content_chars)
                .fold(0u64, u64::saturating_add),
        })
        .fold(0u64, u64::saturating_add);
    chars.div_ceil(4)
}

pub(super) fn estimate_content_chars(block: &peri_model::ContentBlock) -> u64 {
    use peri_model::ContentBlock;
    match block {
        ContentBlock::Text { text } => text.chars().count() as u64,
        ContentBlock::ToolUse { tool_call } => {
            let arguments = serde_json::to_string(tool_call.arguments()).unwrap_or_default();
            tool_call
                .name()
                .chars()
                .count()
                .saturating_add(arguments.chars().count()) as u64
        }
        // 摘要请求不带工具定义；图片/文档只有占位成本，按有界常量估算。
        ContentBlock::Image { .. } | ContentBlock::Document { .. } => {
            crate::agent::token::BINARY_MEDIA_ESTIMATED_TOKENS
        }
        ContentBlock::Reasoning { .. } | ContentBlock::RedactedReasoning { .. } => 0,
        ContentBlock::ProviderState { .. } => {
            crate::agent::token::PROVIDER_REPLAY_ESTIMATED_TOKENS * 4
        }
        ContentBlock::ToolResult { result } => result
            .content
            .iter()
            .map(estimate_content_chars)
            .fold(0u64, u64::saturating_add),
    }
}

/// 构造 Async Compact 的 Human 摘要消息，并使用调用方预先分配的 `id`。
///
/// id 不是在这里现取的：同一批 `flag_updates` 里每条被归档条目都把 `id` 记为
/// [`MessageProjectionDirective::superseded_by`]，两处必须指向同一条消息。
pub(crate) fn build_summary_message(summary: &str, id: MessageId) -> BaseMessage {
    BaseMessage::human(format!(
        "{}\n\n{}",
        crate::agent::compact_v2::CONTINUATION_HINT,
        summary
    ))
    .with_message_id(id)
}
