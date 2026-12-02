use super::fold::EntryStatus;
use super::fold::FoldState;

use super::reminder::ReminderInfo;

/// 用户消息携带的附件展示记录——只保留渲染所需字段。
///
/// [Why 无载荷] `TuiRenderUnit` 逐帧克隆，图片 base64（单张上限 20 MiB）只能留在
/// `PENDING_ATTACHMENTS`、提交请求与 `image_view` 上传仓库里；消息区需要的是
/// 「这条消息带了哪几张图」的记录与摘要身份，而不是图片本身。
///
/// [Why 无文件名] 剪贴板图片没有文件名（`paste.rs` 只拿到字节），展示名
/// `图片 {序号}` 由渲染层按提交顺序本地化，因此这里只需记录顺序（`Vec` 位置）与大小。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserAttachment {
    /// 载荷字节数（解码后）——消息区 meta 行的大小档显示用。
    pub bytes: usize,
    /// 内容摘要——渲染时据此从上传仓库取编码结果（载荷不入视图模型）。
    pub digest: u64,
    /// 媒体类型——缓存键与降级文案。
    pub media: crate::kit::image_view::UploadMedia,
}

impl UserAttachment {
    /// 由标准 base64 载荷（无换行）长度推解码字节数：`len / 4 * 3 - 填充位数`，
    /// 并固化内容摘要（提交后载荷只在仓库里）。
    pub fn from_base64_payload(payload: &str, media_type: &str) -> Self {
        let padding = payload
            .as_bytes()
            .iter()
            .rev()
            .take(2)
            .filter(|byte| **byte == b'=')
            .count();
        let bytes = (payload.len() / 4 * 3).saturating_sub(padding);
        let id = crate::kit::image_view::UploadId::from_payload(payload, media_type);
        Self {
            bytes,
            digest: id.digest,
            media: id.media,
        }
    }

    /// 测试/回放夹具：按已知字节数构造（无载荷可算摘要，摘要恒 0）。
    #[cfg(test)]
    #[must_use]
    pub fn for_bytes(bytes: usize) -> Self {
        Self {
            bytes,
            digest: 0,
            media: crate::kit::image_view::UploadMedia::Other,
        }
    }

    /// 上传仓库身份。
    #[must_use]
    pub fn upload_id(&self) -> crate::kit::image_view::UploadId {
        crate::kit::image_view::UploadId {
            digest: self.digest,
            media: self.media,
        }
    }
}

/// 附件展示名 `图片 {index}`（`index` 1 起）。
///
/// 单一事实源：composer 附件标签与消息区附件记录共用，保证同一张图在两处编号一致。
/// [Why 按序号而非文件名] 剪贴板图片没有文件名（只有字节），序号即身份。
pub fn user_attachment_name(index: usize) -> String {
    crate::i18n::tr_args(
        "attachment-image-name",
        &[(
            "index".to_string(),
            fluent_bundle::FluentValue::from(index as u64),
        )],
    )
}

/// User message bubble -- right-aligned plain text.
#[derive(Debug, Clone)]
pub struct TuiUserBubble {
    pub text: String,
    /// 附件展示记录（按提交顺序）——空 = 纯文本消息。
    pub attachments: Vec<UserAttachment>,
    /// 内容哈希——rebuild 时用于检测是否需重新渲染
    pub content_hash: u64,
    /// 从文本中检测到的 system-reminder 信息。
    /// `None` 表示普通用户消息气泡。
    pub reminder: Option<ReminderInfo>,
    /// 来源标记（§6.1 来源型消息 / §10 interjection 预留，G-Interjection）。
    /// 协议无来源字段（零改动约束），生产构造点恒 `None`（普通提交）；
    /// 渲染时 `Some` 才会在 label 追加 muted 来源。身份字段，不进 content_hash
    /// （同 `message_id` 先例），进 partial_eq。
    pub source: Option<String>,
    /// 持久消息身份——`UserInputDelivered.input_id`（与落库的 `messages.message_id`
    /// 同一 UUID）。历史窗口重开时据此判断 live 尾部是否已实际持有该条目；
    /// 不参与 content_hash，进 partial_eq。回放/本地事件无来源时为 `None`。
    pub message_id: Option<String>,
}

impl TuiUserBubble {
    /// 构造函数——自动从文本中检测 `<system-reminder>` 标签并提取
    /// [`ReminderInfo`]；`source` 填充占位 `None`（协议无来源标记）。
    #[must_use]
    pub fn new(text: String) -> Self {
        Self::with_attachments(text, Vec::new())
    }

    /// 带附件的用户气泡。附件记录并入 `content_hash`（渲染缓存 key，见
    /// `entry_render_cache::ensure`）——否则「同文本、不同附件」不会触发重渲染。
    /// 摘要也计入：同大小不同图片的哈希必须不同（图片身份由内容摘要决定）。
    /// 无附件时哈希与 [`Self::new`] 逐位一致（不改变既有缓存行为）。
    pub fn with_attachments(text: String, attachments: Vec<UserAttachment>) -> Self {
        let mut content_hash = super::hash::tui_hash_str(&text);
        for attachment in &attachments {
            content_hash = super::hash::tui_hash_combine(content_hash, attachment.digest);
            content_hash = super::hash::tui_hash_combine(content_hash, attachment.bytes as u64);
        }
        if !attachments.is_empty() {
            content_hash = super::hash::tui_hash_combine(content_hash, attachments.len() as u64);
        }
        let reminder = super::reminder::detect_reminder(&text);
        TuiUserBubble {
            text,
            attachments,
            content_hash,
            reminder,
            source: None,
            message_id: None,
        }
    }

    /// 绑定持久消息身份（`UserInputDelivered.input_id`）。
    pub fn with_message_id(mut self, message_id: impl Into<String>) -> Self {
        self.message_id = Some(message_id.into());
        self
    }
}

tui_impl_partial_eq!(TuiUserBubble: text, attachments, reminder, source, message_id);

/// TUI 本地消息身份前缀：仅用于缺失 ACP `messageId` 的展示单元折叠键控，
/// 不参与持久条目归属（`live_seal` 必须忽略本地身份）。
pub(crate) const LOCAL_MESSAGE_ID_PREFIX: &str = "local:";

static NEXT_LOCAL_MESSAGE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// 分配进程内唯一的本地消息身份（单调递增，跨 turn/会话不复用）。
#[must_use]
pub(crate) fn next_local_message_id() -> String {
    let id = NEXT_LOCAL_MESSAGE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{LOCAL_MESSAGE_ID_PREFIX}{id}")
}

/// 是否为 TUI 分配的本地身份（非 ACP `messageId`）。
#[must_use]
pub(crate) fn is_local_message_id(id: &str) -> bool {
    id.starts_with(LOCAL_MESSAGE_ID_PREFIX)
}

/// 短回复阈值（字符数，`chars().count()` 口径）：AI 正文**少于**该值时按
/// 过程区形态渲染（缩进 2 格并入过程带）；user 气泡永远不缩进（§6）。
///
/// 取值 120：本机会话全量统计（43.17 万条 assistant 消息中 6.8 万条有可见文本）
/// 显示正文长度 P50 = 68 / P75 = 157 / P90 = 649，分布无天然双峰谷底——120 是
/// 落在 P50 与 P75 之间的产品取舍，不是数据断点。
pub const BRIEF_REPLY_MAX_CHARS: usize = 120;

/// Agent reply bubble -- left-aligned markdown with optional reasoning block.
///
/// Tool invocations are **siblings** (separate `TuiToolCard` entries), not
/// embedded inside the bubble.
#[derive(Debug)]
pub struct TuiAssistantBubble {
    /// Markdown source text.
    pub text: String,
    /// Optional reasoning / thinking block (Anthropic extended thinking etc.).
    pub reasoning: Option<TuiReasoningBlock>,
    /// 身份字段——ACP `messageId`；缺失时由 TUI 分配 `local:` 前缀的本地身份
    /// （进程内唯一，仅供折叠覆盖键，不参与持久条目归属；见 `live_seal`）。
    /// \[G1\] 不进 content_hash（同一消息内容变化不应因 id 失效），进 partial_eq。
    pub message_id: Option<String>,
    /// 本 bubble 文本流式开始的时刻（§6.2 `12.4s`）——仅 trailing 流式段有值；
    /// 折叠 pass 在 phase 离开 PromptRunning 时冻结为 `duration_ms`（镜像
    /// reasoning 的冻结机制），冻结后置 None。身份/时序字段，进 partial_eq。
    pub started_at: Option<std::time::Instant>,
    /// 已冻结的正文时长（毫秒）——仅完成后的 bubble 有值（折叠 pass 冻结，
    /// 此后不再增长）；Running 中为 None。进 partial_eq。
    pub duration_ms: Option<u64>,
    /// 内容哈希——rebuild 时用于检测是否需重新渲染
    pub content_hash: u64,
}

impl Clone for TuiAssistantBubble {
    fn clone(&self) -> Self {
        #[cfg(test)]
        {
            use crate::kit::acp_bridge::{PerfCounter, observe_perf};
            observe_perf(PerfCounter::AssistantCloneCalls, 1);
            observe_perf(
                PerfCounter::AssistantCloneBytes,
                (self.text.len()
                    + self
                        .reasoning
                        .as_ref()
                        .map(|block| block.text.len())
                        .unwrap_or(0)) as u64,
            );
        }
        Self {
            text: self.text.clone(),
            reasoning: self.reasoning.clone(),
            message_id: self.message_id.clone(),
            started_at: self.started_at,
            duration_ms: self.duration_ms,
            content_hash: self.content_hash,
        }
    }
}

impl TuiAssistantBubble {
    /// 计算包含以下内容的 hash：text、reasoning.text、
    /// reasoning.fold/status/is_running/duration、
    /// 正文时长（`duration_secs`，None→0，秒取整）、冻结判别位（`frozen`）。
    ///
    /// sync_cache 的增量路径（`build_bubble_parts`）与 push_view_models 的折叠
    /// pass 都用同一公式，保证修改折叠状态后 hash 一致（G1 三单点）。
    ///
    /// `frozen`（= `started_at.is_none()`）：running→frozen 翻转在同一秒内落地
    /// 时 `duration_secs` 数值可能不变，但渲染内容不同（§6.2 `12.4s` meta 从
    /// 无到有）——hash 必须区分，否则按 hash 分片的渲染缓存持续供应运行中
    /// （无 meta）的旧帧（回归：冻结翻转后 duration meta 缺失/闪烁）。
    ///
    /// 文本部分使用滚动哈希（[`tui_hash_roll`](crate::kit::tui_render_unit::tui_hash_roll)）——流式追加时可由增量维护的
    /// 滚动值直接组合，避免每 token 对全量文本 format! + 哈希。
    /// `message_id` 是身份字段，不参与 hash。
    pub fn compute_hash(
        text: &str,
        reasoning: Option<&TuiReasoningBlock>,
        duration_secs: u64,
        frozen: bool,
    ) -> u64 {
        Self::compute_hash_from_rolls(
            super::hash::tui_hash_roll(text),
            reasoning
                .map(|block| super::hash::tui_hash_roll(&block.text))
                .unwrap_or(0),
            reasoning,
            duration_secs,
            frozen,
        )
    }

    pub(crate) fn compute_hash_from_rolls(
        text_hash: u64,
        reasoning_hash: u64,
        reasoning: Option<&TuiReasoningBlock>,
        duration_secs: u64,
        frozen: bool,
    ) -> u64 {
        let mut h = text_hash;
        if let Some(r) = reasoning {
            h = super::hash::tui_hash_combine(h, reasoning_hash);
            h = super::hash::tui_hash_combine(h, super::fold::fold_state_code(r.fold));
            h = super::hash::tui_hash_combine(h, super::fold::entry_status_code(r.status));
            h = super::hash::tui_hash_combine(h, u64::from(r.is_running));
            h = super::hash::tui_hash_combine(h, r.duration_code());
        }
        h = super::hash::tui_hash_combine(h, duration_secs);
        super::hash::tui_hash_combine(h, u64::from(frozen))
    }

    /// \[G1\] 正文时长对 hash 的确定性贡献：Running 按已耗时秒数（随时间变化，
    /// 触发按秒重建），Completed 按冻结秒数（稳定）。与 `TuiReasoningBlock::duration_code`
    /// 同语义。
    pub fn duration_secs(&self) -> u64 {
        if let Some(started) = self.started_at {
            peri_time::elapsed_since(started).as_secs()
        } else {
            self.duration_ms.unwrap_or(0) / 1000
        }
    }

    /// 根据 text + reasoning + duration 当前值重算 content_hash。
    /// 修改 reasoning.fold/status 或冻结 duration 后必须调用，否则按 hash 分片的
    /// 渲染缓存会命中旧值。
    pub fn recompute_hash(&mut self) {
        self.content_hash = Self::compute_hash(
            &self.text,
            self.reasoning.as_ref(),
            self.duration_secs(),
            // [G1] 冻结判别位 = started_at 是否已清除（running 形态 ↔ 冻结形态）。
            self.started_at.is_none(),
        );
    }

    /// [LOW-5] 稳定身份 hash——排除时变 duration（正文/推理的秒数），供
    /// 复制按钮点击校验使用：运行中 bubble 的 content_hash 每秒随 duration
    /// 漂移，渲染帧与点击事件跨秒边界时按 content_hash 比对会偶发拒绝命中
    /// （下一帧自愈，但点击丢失）。身份校验只关心文本与折叠/状态；
    /// `message_id` 身份字段同样排除（与 compute_hash 口径一致）。
    pub fn stable_identity_hash(text: &str, reasoning: Option<&TuiReasoningBlock>) -> u64 {
        let mut h = super::hash::tui_hash_roll(text);
        if let Some(r) = reasoning {
            h = super::hash::tui_hash_combine(h, super::hash::tui_hash_roll(&r.text));
            h = super::hash::tui_hash_combine(h, super::fold::fold_state_code(r.fold));
            h = super::hash::tui_hash_combine(h, super::fold::entry_status_code(r.status));
            h = super::hash::tui_hash_combine(h, u64::from(r.is_running));
            // 不含 duration_code——时变，不属于身份。
        }
        h
    }

    /// 是否短回复（`text` 字符数 < [`BRIEF_REPLY_MAX_CHARS`]）——文本区/过程区
    /// 形态判定：zone 归属（`transcript::start_zone`/`end_zone`）与渲染前缀
    /// （`render.rs` 正文行）共用，单一权威。空 text（纯 reasoning / 工具轮）
    /// 恒为 true——渲染上无正文可缩进，zone 由 reasoning 分支决定。
    #[must_use]
    pub fn is_brief(&self) -> bool {
        self.text.chars().count() < BRIEF_REPLY_MAX_CHARS
    }
}

tui_impl_partial_eq!(TuiAssistantBubble: text, reasoning, message_id, started_at, duration_ms);

impl Eq for TuiAssistantBubble {}

// ---------------------------------------------------------------------------
// Shared helper types
// ---------------------------------------------------------------------------

/// Collapsible reasoning / thinking block。
///
/// 折叠三态由 [`FoldState`] 表达（spec §7）；`collapsed()` 访问器映射
/// `Collapsed → true`，供渲染层保持折叠/展开二元行为。
///
/// 时长（§6.3 `Thought for 12s`）：
/// - Running 块：`started_at = Some(t0)`，渲染层按 `elapsed()` 显示秒数；
///   hash 含按秒取整的 elapsed——流式期间时长文本随 token 重建刷新。
/// - Completed 块：`duration_ms = Some(冻结值)`（segment flush 或折叠 pass
///   在 phase 离开 PromptRunning 时冻结），hash 稳定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuiReasoningBlock {
    pub text: String,
    /// 折叠状态——由折叠 pass（spec §7 表）与用户覆盖（FOLD_OVERRIDES）驱动。
    pub fold: FoldState,
    /// 生命周期状态——trailing 流式段 Running，冻结/完成后 Completed。
    pub status: EntryStatus,
    /// 是否仍在流式输出（status == Running 的冗余标志，供渲染层快速判断）。
    pub is_running: bool,
    /// 推理开始时间——仅 Running 块有值（渲染 elapsed；hash 按秒取整）。
    pub started_at: Option<std::time::Instant>,
    /// 已冻结的推理时长（毫秒）——仅 Completed 块有值（折叠 pass / segment
    /// flush 时冻结，此后不再增长）。身份/时序字段，确定性参与 hash（G1）。
    pub duration_ms: Option<u64>,
}

impl TuiReasoningBlock {
    /// 折叠二元访问器——渲染层沿用现有语义：`Collapsed → true`。
    #[must_use]
    pub fn collapsed(&self) -> bool {
        self.fold == FoldState::Collapsed
    }

    /// \[G1\] 推理时长对 hash 的确定性贡献：Running 按已耗时秒数（随时间变化，
    /// 触发按秒重建刷新时长文本），Completed 按冻结秒数（稳定）。
    /// Completed 且 `duration_ms` 为 None（历史恢复路径，时长不可得）→ 特殊码
    /// `u64::MAX`，与 `Some(0)` 区分——渲染层省略时长（`思考了 · N 行`），
    /// 文本与 `思考了 0 秒 · N 行` 不同，hash 必须不同（防渲染缓存陈旧帧）。
    pub fn duration_code(&self) -> u64 {
        if self.is_running {
            let ms = self
                .started_at
                .map(|t| peri_time::elapsed_since(t).as_millis() as u64)
                .unwrap_or(0);
            ms / 1000
        } else {
            self.duration_ms.map(|ms| ms / 1000).unwrap_or(u64::MAX)
        }
    }

    /// 展示用时长（秒数）：Running 取当前已耗时，Completed 取冻结值。
    pub fn duration_secs(&self) -> u64 {
        self.duration_secs_at(peri_time::monotonic_now())
    }

    pub(crate) fn duration_secs_at(&self, now: peri_time::Instant) -> u64 {
        if self.is_running {
            self.started_at
                .map(|t| now.saturating_duration_since(t).as_secs())
                .unwrap_or(0)
        } else {
            self.duration_ms.unwrap_or(0) / 1000
        }
    }
}
