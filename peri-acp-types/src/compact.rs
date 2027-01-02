//! Compact 契约类型与投影提取函数（自 peri-agent 迁入；`peri-agent::agent::compact_v2`
//! 与 `peri-agent::agent::events` 保留 re-export）。

use serde::{Deserialize, Serialize};

use crate::event::CompactFileInfo;
use crate::messages::BaseMessage;

/// 摘要消息的内部续接标记。
///
/// 必须保持单行：识别方按完整首行匹配，不解析多行结构。
pub const CONTINUATION_HINT: &str = "[Context has been compacted. The summary below replaces history. The summary and retained tail are your working memory: continue from the current task and next action in the summary instead of re-reading summarized files in bulk. Use the cumulative modified-files list from the summary (preserve it across later compactions and cover every historical modification in the final answer, not just the latest round) and the summary pending-edit verbatim snippets first: files with a saved snippet can be edited directly without re-reading the whole file; when exact text is still missing, read only the minimal necessary slice (offset/limit), then edit or verify immediately; do not pre-read all files before acting. For each active skill in Recovery resources whose body was archived, including preloads, use SkillTool by exact name before the next work that depends on it. Its body is authoritative. If a reload fails, follow its guidance (DiscoverSkillsTool when directed) or report it cannot be recovered. A newer explicit user instruction takes precedence. Wait for needed results. Check state only if it can change the next action.]";

/// 历史摘要使用过的第一版 skill 恢复提示。
const LEGACY_SKILL_RECOVERY_HINT: &str = "[Context has been compacted. The summary below replaced earlier history. If it contains Recovery resources, before any other tool call use SkillTool to reload each listed, non-preloaded skill by its exact canonical name. If a reload fails, use the failure guidance, including DiscoverSkillsTool when directed, or report that the skill cannot be recovered. Rules in the summary are hints; the reloaded body is authoritative. A newer explicit user instruction takes precedence.]";

/// 历史持久化摘要使用过的旧续接标记。
///
/// 只用于兼容识别旧持久化摘要，不再写入新摘要。
pub const LEGACY_CONTINUATION_HINT: &str =
    "[Context has been compacted. Continue working based on the summary above.]";

/// 摘要续接标记必须作为完整首行出现；同时识别历史持久化格式。
pub fn is_continuation_hint(text: &str) -> bool {
    let text = text.trim_start();
    [
        CONTINUATION_HINT,
        LEGACY_SKILL_RECOVERY_HINT,
        LEGACY_CONTINUATION_HINT,
    ]
    .into_iter()
    .any(|hint| {
        text.strip_prefix(hint)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('\n'))
    })
}

/// 旧事件中升级到 Full Compact 的原因，保留用于兼容读取。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FullEscalationReason {
    /// Micro 回收不足
    InsufficientReclaim,
    /// 历史事件的强制阈值
    ForceThresholdExceeded,
    /// 历史驻留字节超过独立预算
    ResidentHistoryBudgetExceeded,
    /// 手动触发
    ManualForce,
}

/// Compact 事件结果。当前异步路径发出 Applied 或 Failed，旧变体供历史读取。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactOutcome {
    Applied,
    Failed,
    /// 本轮未应用 Compact。
    Skipped,
    /// Micro 规划或提交失败；未发布新投影。
    MicroFailed,
    /// 已应用 Micro Compact。
    MicroApplied,
    /// 已应用 Smart Compact。
    SmartApplied,
    /// 已成功应用 Full Compact。
    FullApplied,
    /// Full Compact 未成功应用。
    FullFailed,
    /// 仅估算了 Compact 收益，未修改 transcript。
    Shadowed,
    /// 达到 Micro 触发区间，但合法候选的净收益不足或候选为空；本轮延后提交。
    ///
    /// 延后不是失败：不写 transcript、不做归档正文验证、不增加失败计数。
    Deferred,
    /// 已应用 Micro Compact，但后续 Full Compact 失败。
    MicroAppliedThenFullFailed,
    /// 已应用 Smart Compact，但后续 Full Compact 失败。
    SmartAppliedThenFullFailed,
    /// Compact 已提交（transcript 已修改），但在事件发送前被取消（G6）。
    InterruptedAfterCommit,
    /// Compact 被取消且未提交任何变更（S1.4：CompactEnded 结束观测用）。
    Interrupted,
}

impl CompactOutcome {
    /// 是否已在 transcript 中应用 Compact 变更。
    #[must_use]
    pub fn has_applied_change(self) -> bool {
        matches!(
            self,
            Self::Applied
                | Self::MicroApplied
                | Self::SmartApplied
                | Self::FullApplied
                | Self::MicroAppliedThenFullFailed
                | Self::SmartAppliedThenFullFailed
                | Self::InterruptedAfterCommit
        )
    }

    /// 历史事件是否已成功应用 Full Compact。
    #[must_use]
    pub fn is_full_applied(self) -> bool {
        matches!(self, Self::FullApplied)
    }

    /// 是否为「收益不足的主动延后」。延后不是失败。
    #[must_use]
    pub fn is_deferred(self) -> bool {
        matches!(self, Self::Deferred)
    }
}

/// 旧版 Micro 延后的结构化原因，保留用于历史事件解码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactDeferralReason {
    /// 净收益 G 低于最小收益门槛 M。
    InsufficientGain,
    /// 没有通过内容与协议校验的合法候选。
    NoCandidates,
    /// 缺少上下文窗口（C == 0），不执行比例型自动 Micro。
    MissingContextBudget,
}

/// 延后事实：原因与同一冻结请求中的收益口径。
///
/// `estimated_gain_tokens` 是最终完整渲染后的净减少量（G），
/// `min_gain_tokens` 是完整上下文窗口的 10% 向上取整（M）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactDeferral {
    pub reason: CompactDeferralReason,
    pub estimated_gain_tokens: u64,
    pub min_gain_tokens: u64,
}

/// 从消息历史提取保留的文件信息。
pub fn extract_file_info(messages: &[BaseMessage]) -> Vec<CompactFileInfo> {
    let mut files = Vec::new();
    for msg in messages {
        let content = msg.content();
        if let Some(rest) = content.strip_prefix("[最近读取的文件: ") {
            let path = rest.lines().next().unwrap_or("");
            let line_count = rest.lines().count().saturating_sub(1);
            if !path.is_empty() {
                files.push(CompactFileInfo {
                    path: path.to_string(),
                    lines: line_count,
                });
            }
        }
    }
    files
}

/// 从消息历史提取保留的 Skill 名称列表。
pub fn extract_skill_names<'a>(messages: impl IntoIterator<Item = &'a BaseMessage>) -> Vec<String> {
    let mut skills = Vec::new();
    for msg in messages {
        let content = msg.content();
        if let Some(rest) = content.strip_prefix("[激活的 Skill 指令: ") {
            // The canonical activation header closes with `]`; strip it so the
            // recovery list carries the reloadable name, not the marker syntax.
            let name = rest
                .lines()
                .next()
                .unwrap_or("")
                .trim_end_matches(']')
                .trim();
            if !name.is_empty() {
                skills.push(name.to_string());
            }
        }
    }
    skills
}

/// 从 `SkillTool` 调用中提取 skill 名（去重，保持首次出现顺序）。
///
/// 激活标记覆盖预加载/用户显式激活的 skill；本函数覆盖模型在对话中主动
/// 通过 `SkillTool(skill_name)` 加载的 skill。两者合并后才能保证 compact
/// 后的恢复清单不依赖摘要模型是否记得每一行。
pub fn extract_skill_tool_names<'a>(
    messages: impl IntoIterator<Item = &'a BaseMessage>,
) -> Vec<String> {
    let mut skills = Vec::new();
    for msg in messages {
        for call in msg.tool_calls() {
            if call.name != "SkillTool" {
                continue;
            }
            let Some(name) = call
                .arguments
                .get("skill_name")
                .and_then(|value| value.as_str())
            else {
                continue;
            };
            push_unique(&mut skills, name);
        }
    }
    skills
}

/// 从早期 continuation 摘要的 `SkillTool("name")` 恢复 skill 清单。
///
/// 历史版本归档的原始 `SkillTool` 调用可能已从热态释放。
/// 恢复旧会话时可从 continuation 摘要中读取当时保存的技能清单。
pub fn extract_skill_names_from_summaries<'a>(
    messages: impl IntoIterator<Item = &'a BaseMessage>,
) -> Vec<String> {
    let sections = extract_skill_recovery_sections(messages);
    let mut skills = sections.active;
    for name in sections.historical {
        push_unique(&mut skills, &name);
    }
    skills
}

/// Skill names carried by earlier continuation summaries, split by section.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SkillRecoverySections {
    /// Recovery resources: still-active reload obligations.
    pub active: Vec<String>,
    /// Historical skills: inventory only, not reload obligations.
    pub historical: Vec<String>,
}

/// Parse one continuation summary's recovery sections.
///
/// A heading starts a section; the next heading at the same or a higher level
/// ends it, so a `## Next steps` list after `## Recovery resources` is not an
/// active skill. Only canonical entries inside the section count. Summaries
/// may also carry explicit legacy reload directives or `SkillTool("...")`
/// entries before the first heading.
pub fn parse_skill_recovery_sections(text: &str) -> SkillRecoverySections {
    parse_skill_recovery_for_append(text).sections
}

/// Extra context for completing a model draft. Only positive entries are
/// carried to later summaries. A withdrawal applies to this draft alone.
#[derive(Default)]
pub struct SkillRecoveryDraft<'a> {
    pub sections: SkillRecoverySections,
    pub withdrawn: Vec<String>,
    /// Close truncated Markdown before appending a hard guarantee.
    pub open_fence: Option<&'a str>,
}

/// Parse the model draft and recover its append position.
pub fn parse_skill_recovery_for_append(text: &str) -> SkillRecoveryDraft<'_> {
    let mut draft = SkillRecoveryDraft::default();
    let mut current: Option<(RecoverySection, usize)> = None;
    let mut preamble = true;
    let mut fence: Option<&str> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(open) = fence {
            if trimmed.starts_with(open) && trimmed.bytes().all(|b| b == open.as_bytes()[0]) {
                fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let width = trimmed
                .bytes()
                .take_while(|b| *b == trimmed.as_bytes()[0])
                .count();
            fence = Some(&trimmed[..width]);
            continue;
        }
        if is_continuation_hint(trimmed) {
            continue;
        }
        if let Some(level) = heading_level(trimmed) {
            preamble = false;
            let lowered = trimmed.to_ascii_lowercase();
            if lowered.contains("recovery resources") {
                current = Some((RecoverySection::Active, level));
            } else if lowered.contains("historical skills") {
                current = Some((RecoverySection::Historical, level));
            } else if current.is_some_and(|(_, current_level)| level <= current_level) {
                current = None;
            }
            continue;
        }
        if current.is_some() || preamble {
            // A later generated heading must not erase a legacy directive.
            let section = current.map(|(section, _)| section);
            collect_recovery_entries(trimmed, section, &mut draft);
        }
    }
    let sections = &mut draft.sections;
    sections
        .historical
        .retain(|name| !sections.active.contains(name));
    draft.open_fence = fence;
    draft
}

/// Parse the recovery sections of earlier continuation summaries.
pub fn extract_skill_recovery_sections<'a>(
    messages: impl IntoIterator<Item = &'a BaseMessage>,
) -> SkillRecoverySections {
    let mut merged = SkillRecoverySections::default();
    for msg in messages {
        let BaseMessage::Human { .. } = msg else {
            continue;
        };
        let content = msg.content();
        if !is_continuation_hint(&content) {
            continue;
        }
        let draft = parse_skill_recovery_for_append(&content);
        merged.active.retain(|name| !draft.withdrawn.contains(name));
        let sections = draft.sections;
        for name in sections.active {
            push_unique(&mut merged.active, &name);
        }
        for name in sections.historical {
            push_unique(&mut merged.historical, &name);
        }
    }
    let active = merged.active.clone();
    merged.historical.retain(|name| !active.contains(name));
    merged
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecoverySection {
    Active,
    Historical,
}

fn heading_level(line: &str) -> Option<usize> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    (hashes > 0 && line[hashes..].starts_with(' ')).then_some(hashes)
}

impl SkillRecoveryDraft<'_> {
    // Preserve order: an explicit exit cancels earlier activations and a
    // later activation restores the obligation. Inventory alone does neither.
    fn record(&mut self, section: Option<RecoverySection>, name: &str, withdrawn: bool) {
        let name = name.trim();
        if withdrawn {
            self.sections.active.retain(|active| active != name);
            push_unique(&mut self.withdrawn, name);
            push_unique(&mut self.sections.historical, name);
        } else if section == Some(RecoverySection::Historical) {
            push_unique(&mut self.sections.historical, name);
        } else {
            self.withdrawn.retain(|prior| prior != name);
            push_unique(&mut self.sections.active, name);
        }
    }
}

// Recovery resources also contains paths, task state and contracts. A bullet
// or a mention in prose is not evidence of activation. Match the entry forms
// emitted by the summary prompt and hard guarantee, plus explicit legacy forms.
fn collect_recovery_entries(
    line: &str,
    section: Option<RecoverySection>,
    draft: &mut SkillRecoveryDraft<'_>,
) {
    let ordinal = line.trim_start_matches(|c: char| c.is_ascii_digit());
    let bullet = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| {
            if ordinal == line {
                return None;
            }
            ordinal
                .strip_prefix(". ")
                .or_else(|| ordinal.strip_prefix(") "))
        });
    let item = bullet.unwrap_or(line).trim_start();
    let mut rest = item;
    while let Some(call) = rest
        .trim_start_matches(['`', '*'])
        .strip_prefix("SkillTool(\"")
    {
        let Some((name, tail)) = call.split_once("\")") else {
            return;
        };
        if name.contains('"') {
            return;
        }
        let tail = tail.trim_start_matches(['`', '*']).trim_start();
        let next = tail
            .strip_prefix([',', '，', ';', '；', '、', '/'])
            .or_else(|| tail.strip_prefix("and "))
            .or_else(|| tail.strip_prefix("与 "));
        let withdrawn = next.is_none() && section.is_some() && explicitly_withdrawn(tail);
        draft.record(section, name, withdrawn);
        let Some(next) = next else { return };
        rest = next.trim_start();
    }
    // The old inventory uses a bare quoted name. In the active section
    // require a positive marker so quoted file names are never promoted.
    if let Some((name, tail)) = item.strip_prefix('`').and_then(|s| s.split_once('`')) {
        if bullet.is_some() {
            match (section, tail.trim()) {
                (Some(RecoverySection::Historical), "")
                | (Some(RecoverySection::Active), "— active" | "— active in this session") => {
                    draft.record(section, name, false)
                }
                (Some(_), status) if explicitly_withdrawn(status) => {
                    draft.record(section, name, true)
                }
                _ => {}
            }
        }
        return;
    }
    if section == Some(RecoverySection::Historical) {
        return;
    }
    let directive = item.strip_prefix("Recovery: reload ");
    if let Some(rest) = directive.or_else(|| item.strip_prefix("reload ")) {
        if let Some(quoted) = rest.strip_prefix('`') {
            if let Some((name, _)) = quoted.split_once('`') {
                draft.record(section, name, false);
            }
        } else if let Some(name) = directive.and_then(|s| s.split_whitespace().next()) {
            draft.record(section, name.trim_end_matches([',', '.', ';']), false);
        }
    }
}

// An ended mode can be mentioned alongside its original invocation. Do not
// turn that same mention back into a reload order when completing the draft.
fn explicitly_withdrawn(status: &str) -> bool {
    let status = status.trim_end_matches('.').to_ascii_lowercase();
    (status.contains("explicitly retracted")
        && !status.contains("not explicitly retracted")
        && status.ends_with("not an active obligation"))
        || matches!(
            status.trim_start_matches(['—', '-', ' ']),
            "explicitly ended" | "explicitly ended; do not reload"
        )
}

fn push_unique(skills: &mut Vec<String>, name: &str) {
    let name = name.trim();
    if !name.is_empty() && !skills.iter().any(|existing| existing == name) {
        skills.push(name.to_owned());
    }
}

// ─── CompactConfig（自 peri-agent 迁入；`peri-agent::agent::compact_v2::config`
// 保留 re-export）────────────────────────────────────────────────────────────

use std::collections::HashMap;

use crate::tools::ContextRetention;

/// Async Compact 自动触发阈值的默认窗口比例。
pub const DEFAULT_ASYNC_COMPACT_THRESHOLD: f64 = 0.65;
/// Async Compact 自动触发阈值的硬顶窗口比例；更宽松的配置按此执行。
pub const MAX_ASYNC_COMPACT_THRESHOLD: f64 = 0.95;
/// 整份压缩后按 token 预算保留的最近真实用户消息默认上限。
pub const DEFAULT_COMPACT_USER_MESSAGE_MAX_TOKENS: u32 = 20_000;

fn default_true() -> bool {
    true
}
fn default_async_compact_threshold() -> f64 {
    DEFAULT_ASYNC_COMPACT_THRESHOLD
}
fn default_compact_user_message_max_tokens() -> u32 {
    DEFAULT_COMPACT_USER_MESSAGE_MAX_TOKENS
}
/// 显式配置只可增加保护；语义策略来自工具目录，不再按名字永久豁免。
fn default_excluded_tools() -> Vec<String> {
    Vec::new()
}
fn default_summary_max_tokens() -> u32 {
    16000
}
/// 单次异步压缩内允许的逻辑摘要生成次数（首轮 + 恢复）。
fn default_summary_max_requests() -> u32 {
    3
}
/// 历史正文驻留预算默认 128 MiB（`own + inherited` 的 `reserved` 下界）。
fn default_max_resident_history_bytes() -> u64 {
    128 * 1024 * 1024
}
/// serde 反序列化时校验触发阈值：非法（非有限或负数）回落到文档默认值，
/// 超过硬顶按硬顶 clamp；绝不把笔误 clamp 成 0.0 造成每轮必触发。
fn deserialize_threshold_range<'de, D>(deserializer: D) -> Result<f64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = f64::deserialize(deserializer)?;
    if !val.is_finite() || val < 0.0 {
        tracing::warn!(
            "compact_v2 配置: async_compact_threshold={val} 非法（负数或非有限），回落默认 {DEFAULT_ASYNC_COMPACT_THRESHOLD}"
        );
        return Ok(DEFAULT_ASYNC_COMPACT_THRESHOLD);
    }
    if val > MAX_ASYNC_COMPACT_THRESHOLD {
        tracing::warn!(
            "compact_v2 配置: async_compact_threshold={val} 超过硬顶 {MAX_ASYNC_COMPACT_THRESHOLD}，已 clamp 到硬顶"
        );
        return Ok(MAX_ASYNC_COMPACT_THRESHOLD);
    }
    Ok(val)
}

/// Compact 系统配置（纯数据契约；配置来源为外部配置文件）。
///
/// 反序列化时自动 clamp 阈值到 [0.0, 1.0] 并 warn，防止配置错误导致
/// budget 检查被静默绕过。摘要仅异步生成。旧键 `auto_compact_enabled`、
/// `auto_compact_threshold` 作为 alias 继续可读；已废弃的 `auto_compact_target`
/// 不再有对应字段，serde 会忽略它且不参与任何行为。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactConfig {
    #[serde(default = "default_true", alias = "auto_compact_enabled")]
    pub async_compact_enabled: bool,
    /// Async Compact 自动触发阈值（窗口比例，0.0–0.95），默认 0.65，硬顶 0.95。
    #[serde(
        default = "default_async_compact_threshold",
        alias = "auto_compact_threshold",
        deserialize_with = "deserialize_threshold_range"
    )]
    pub async_compact_threshold: f64,
    /// 整份压缩后按 token 预算保留尾部的上限；默认 20000，实际还受窗口五分之一
    /// 及比例阈值扣除固定请求前缀后的余量限制。
    ///
    /// 尾部从最新消息向前累积到预算边界，边界按工具调用/结果配对对齐。
    #[serde(default = "default_compact_user_message_max_tokens")]
    pub compact_user_message_max_tokens: u32,
    /// 显式附加保护工具名；默认空，工具目录中的语义保护仍优先。
    #[serde(default = "default_excluded_tools", alias = "micro_excluded_tools")]
    pub excluded_tools: Vec<String>,
    /// Async Compact 摘要的**长度目标上限**（不是 provider 输出上限的覆写）。
    ///
    /// 有效目标 = `min(summary_max_tokens, 当前模型已解析的单次输出上限)`；目标只
    /// 影响提示词中的长度说明，实际请求预算仍来自同一已解析上限，二者同源（H6）。
    /// 模型上限无法解析时目标取本值，请求沿用 provider 默认。零值不是「不限」，
    /// 而是明确的配置错误（`CompactSummaryBudgetInvalid`）。
    #[serde(default = "default_summary_max_tokens")]
    pub summary_max_tokens: u32,
    /// 单次异步压缩内允许的逻辑摘要生成次数（首轮 1 次 + 恢复至多 N-1 次）。
    ///
    /// 空响应重新生成、截断续写与格式补全共用这一个预算：每次调用摘要模型前
    /// 递增计数，绝不发起第 N+1 次逻辑生成。值为 1 时只运行首次生成（不恢复）；
    /// 0 不是「不限」，而是明确的配置错误（`CompactSummaryBudgetInvalid`）。
    #[serde(default = "default_summary_max_requests")]
    pub summary_max_requests: u32,
    /// 历史正文驻留字节上限（`own + inherited` 的 `reserved` 下界之和）。
    ///
    /// 超限时尝试发起异步压缩。
    /// 不做硬准入或终止运行。0 表示关闭该门控。
    #[serde(default = "default_max_resident_history_bytes")]
    pub max_resident_history_bytes: u64,
    // ── Retention Metadata ──────────────────────────────────────────────
    /// 工具 retention 映射（工具名小写 → retention 分类）
    /// 只可增加保护，不可覆盖工具目录中的硬语义保护或授权未知副作用退场。
    /// planner 从当前工具目录快照获取权威策略，配置不重新定义工具语义。
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub tool_retention_map: HashMap<String, ContextRetention>,
}

impl Default for CompactConfig {
    fn default() -> Self {
        Self {
            async_compact_enabled: default_true(),
            async_compact_threshold: default_async_compact_threshold(),
            compact_user_message_max_tokens: default_compact_user_message_max_tokens(),
            excluded_tools: default_excluded_tools(),
            summary_max_tokens: default_summary_max_tokens(),
            summary_max_requests: default_summary_max_requests(),
            max_resident_history_bytes: default_max_resident_history_bytes(),
            tool_retention_map: HashMap::new(),
        }
    }
}

/// 已删除的 compact 配置键（旧配置文件仍可能携带）。
///
/// `ptl_max_retries` 从不参与运行，已从配置模型、默认值与文档中删除。类型化模型
/// 不再认识该键，serde 会静默忽略它——所以调用方必须在**原始文档**上核对并给出
/// 显式迁移诊断，不能让它悄悄换语义。
pub const LEGACY_COMPACT_KEYS: [&str; 1] = ["ptl_max_retries"];

impl CompactConfig {
    /// 生效的 Async Compact 触发阈值比例：非有限或负数回落默认值，
    /// 超过硬顶按硬顶 clamp。触发判定与保留尾预算共用这一口径。
    #[must_use]
    pub fn effective_async_compact_threshold(&self) -> f64 {
        let threshold = self.async_compact_threshold;
        if threshold.is_finite() && threshold >= 0.0 {
            threshold.min(MAX_ASYNC_COMPACT_THRESHOLD)
        } else {
            DEFAULT_ASYNC_COMPACT_THRESHOLD
        }
    }

    /// 在已有配置基础上应用环境变量覆盖
    pub fn apply_env_overrides(&mut self) {
        if std::env::var("DISABLE_COMPACT").is_ok() {
            self.async_compact_enabled = false;
        }
        if std::env::var("DISABLE_AUTO_COMPACT").is_ok() {
            self.async_compact_enabled = false;
        }
        if let Ok(val) = std::env::var("COMPACT_THRESHOLD") {
            if let Ok(threshold) = val.parse::<f64>() {
                if (0.0..=1.0).contains(&threshold) {
                    self.async_compact_threshold = threshold.min(MAX_ASYNC_COMPACT_THRESHOLD);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "compact_recovery_test.rs"]
mod recovery_tests;
