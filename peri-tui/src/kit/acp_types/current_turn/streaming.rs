use super::super::tool_card::ToolCardAccumulator;
use super::{CurrentTurn, PendingNote, TurnSegment};
use crate::kit::tui_render_unit::TuiNoteLevel;
use crate::kit::tui_render_unit::TuiRenderUnit;
use crate::kit::tui_render_unit::TuiSystemNote;

impl CurrentTurn {
    /// If text has grown since the last `AssistantText` segment, push a new
    /// segment capturing the delta (both text and reasoning boundaries).
    ///
    /// 冻结时把当前 open 区域的滚动哈希存入段记录——此后该段内容不再变化，
    /// 缓存重建可直接 O(1) 取用，无需对冻结段重新哈希。
    /// 推理时长同刻冻结（§6.3 `Thought for Ns`）——flush 后不再增长。
    pub(super) fn flush_text_segment(&mut self) {
        let current_text = self.text.len();
        let current_reasoning = self.reasoning.len();
        if current_text > self.last_text_flush || current_reasoning > self.last_reasoning_flush {
            let reasoning_duration_ms = self.trailing_reasoning_frozen_ms.or_else(|| {
                self.reasoning_started_at
                    .map(|t| peri_time::elapsed_since(t).as_millis() as u64)
            });
            // [Fix think-end] flush 把旧 trailing 变成新段：缓存尾部残留的是
            // flush 前的 trailing bubble（推理块 Running 形态），索引错位后
            // sync_cache 的 `len() <= i` 守卫会复用陈旧缓存——推理段恒 Running，
            // 动画空转到 turn 结束折叠 pass 才冻结（思考→工具场景实测必现）。
            // 段计数以 push 前的 segments.len() 为基准：缓存 = 段数（无 trailing）
            // 或段数+1（有 trailing），flush 后缓存应回落到新段数。丢弃尾部
            // 失效元素（flush 前 trailing 至多一个），保留历史冻结段。
            let seg_len_before_push = self.segments.len();
            self.segments.push(TurnSegment::AssistantText {
                text_end_byte: current_text,
                reasoning_end_byte: current_reasoning,
                text_hash: self.open_text_hash,
                reasoning_hash: self.open_reasoning_hash,
                // flush 发生在 last_message_id 更新之前（append_text/append_reasoning
                // 先 flush 旧段再换新 id）——此处记录的是本段自己的 message id。
                // 缺失 ACP id 时使用 trailing 段分配的本地身份（跨 token 稳定）。
                message_id: self.trailing_message_id.clone(),
                reasoning_duration_ms,
            });
            while self.cached_view_models.len() > seg_len_before_push {
                self.cached_view_models.pop_back();
            }
            self.last_text_flush = current_text;
            self.last_reasoning_flush = current_reasoning;
            self.open_text_hash = 0;
            self.open_reasoning_hash = 0;
            // 段切走后新消息重新分配展示身份（real id 或本地 id）。
            self.trailing_message_id = None;
            // 段切走后新消息的推理重新计时（幂等：无增长时 no-op 不重置）。
            self.trailing_reasoning_frozen_ms = None;
            self.reasoning_started_at = None;
            self.text_started_at = None;
        }
        // 必须在缓存尾部截断之后落 note：同步 cache 的 `len() <= i` 守卫要求
        // `segments[i] ↔ cached_view_models[i]` 对齐。无增长时本就无 trailing 可截断。
        self.materialize_pending_notes();
    }

    /// 按 FIFO 把待落 note 转成 `SystemNote` 段。
    ///
    /// 只由 [`Self::flush_text_segment`] 在文本段冻结后调用；不得再调用
    /// `flush_text_segment`（会递归）。归档路径走 [`Self::take_pending_notes`]。
    fn materialize_pending_notes(&mut self) {
        if self.pending_notes.is_empty() {
            return;
        }
        for note in self.pending_notes.drain(..) {
            self.segments.push(TurnSegment::SystemNote {
                text: note.text,
                level: note.level,
                content_hash: note.content_hash,
                standalone: note.standalone,
            });
        }
        self.invalidate_cache();
    }

    /// 取出待落 note 并转成渲染单元，供 turn 归档追加到 committed。
    ///
    /// 归档不能为落 note 而 flush trailing 文本（会丢失正文时长），因此调用方
    /// 先归档含 trailing 气泡的 `view_models()`，再追加本方法结果。
    pub(crate) fn take_pending_notes(&mut self) -> Vec<TuiRenderUnit> {
        self.pending_notes
            .drain(..)
            .map(|note| {
                TuiRenderUnit::TuiSystemNote(TuiSystemNote {
                    text: note.text,
                    level: note.level,
                    content_hash: note.content_hash,
                    standalone: note.standalone,
                })
            })
            .collect()
    }

    /// 维护 trailing 段的展示身份：ACP `messageId` 优先；缺失时分配一次
    /// TUI 本地 id 并在该段内保持不变，使逐 token 重建后的折叠覆盖仍命中。
    fn note_trailing_message_id(&mut self, message_id: Option<&str>) {
        match message_id {
            Some(id) => self.trailing_message_id = Some(id.to_owned()),
            None if self.trailing_message_id.is_none() => {
                self.trailing_message_id =
                    Some(crate::kit::tui_render_unit::next_local_message_id());
            }
            None => {}
        }
    }

    /// Append a text chunk from `"text-chunk"`.
    ///
    /// If `message_id` differs from the previous chunk, a new assistant message
    /// has started — the pending text is flushed as a separate segment so the
    /// renderer can show it in its own bubble rather than merging it into one blob.
    ///
    /// 推理结束推断（方案 1）：模型流中 thinking block 必先于 text block——
    /// 文本到达即意味着本消息的推理已结束。冻结 trailing 推理块（`◐ Thinking…`
    /// 动画停止，显示 `Thought for Ns`），正文继续流式。与 messageId 变化
    /// flush 互补：messageId 缺失时（v1 兼容路径）同样生效；幂等（已冻结后
    /// no-op，连续文本块不重复冻结）。
    pub fn append_text(&mut self, t: &str, message_id: Option<&str>) {
        if let Some(prev_id) = &self.last_message_id
            && let Some(new_id) = message_id
            && prev_id != new_id
        {
            self.flush_text_segment();
        }
        self.last_message_id = message_id.map(str::to_owned);
        self.note_trailing_message_id(message_id);
        self.push_text(t);
    }

    fn push_text(&mut self, t: &str) {
        if self.trailing_reasoning_frozen_ms.is_none()
            && self.reasoning.len() > self.last_reasoning_flush
        {
            // 冻结推理时长（reasoning_started_at 仍存活：freeze_trailing/折叠 pass
            // 的换算不依赖本字段被清除，两套机制互不干扰）。
            self.trailing_reasoning_frozen_ms = self
                .reasoning_started_at
                .map(|t| peri_time::elapsed_since(t).as_millis() as u64);
        }
        self.text.push_str(t);
        self.open_text_hash =
            crate::kit::tui_render_unit::tui_hash_roll_update(self.open_text_hash, t);
        self.text_started_at
            .get_or_insert_with(peri_time::monotonic_now);
        self.active = true;
        self.invalidate_cache();
    }

    /// Append a reasoning chunk from `"reasoning-chunk"`.
    ///
    /// Same `message_id` semantics as `append_text`: a new ID triggers
    /// a text segment flush so reasoning and text for different messages
    /// are separated.
    pub fn append_reasoning(&mut self, t: &str, message_id: Option<&str>) {
        if let Some(prev_id) = &self.last_message_id
            && let Some(new_id) = message_id
            && prev_id != new_id
        {
            self.flush_text_segment();
        }
        self.last_message_id = message_id.map(|s| s.to_string());
        self.note_trailing_message_id(message_id);
        self.push_reasoning(t);
    }

    pub(crate) fn starts_child_bubble(&self, message_id: Option<&str>, reasoning: bool) -> bool {
        crate::kit::subagent_preview::starts_new_bubble(
            self.last_message_id.as_deref(),
            message_id,
            self.text.len() > self.last_text_flush,
            reasoning,
        )
    }

    /// ACP ids delimit messages, but can repeat across child bubbles. Assign a
    /// stable local fold key per bubble, including when the first chunk lacks an id.
    pub(crate) fn append_child_chunk(
        &mut self,
        t: &str,
        message_id: Option<&str>,
        reasoning: bool,
    ) {
        if self.starts_child_bubble(message_id, reasoning) {
            self.flush_text_segment();
        }
        if self.trailing_message_id.is_none() || message_id.is_some() {
            self.last_message_id = message_id.map(str::to_owned);
        }
        self.note_trailing_message_id(None);
        if reasoning {
            self.push_reasoning(t);
        } else {
            self.push_text(t);
        }
    }

    fn push_reasoning(&mut self, t: &str) {
        self.reasoning.push_str(t);
        self.open_reasoning_hash =
            crate::kit::tui_render_unit::tui_hash_roll_update(self.open_reasoning_hash, t);
        self.reasoning_started_at
            .get_or_insert_with(peri_time::monotonic_now);
        self.active = true;
        self.invalidate_cache();
    }

    /// Begin a new tool card from `"tool-started"`.
    ///
    /// Flushes any pending text as a segment BEFORE pushing the tool,
    /// so text spoken before the tool call appears in its own bubble.
    ///
    /// Agent 卡片晚于自己的子分组到达时（事件乱序，见
    /// `adopt_pending_subagent_group`），在此认领待配对分组段——分组不得挂在
    /// 别的（仍在 loading 的）Agent 调用之下。
    pub fn start_tool(&mut self, tool: ToolCardAccumulator) {
        // 防御：相同 tool_id 不应重复 start（同一轮内 tool_id 唯一）。
        // [Fix think-end] agent 侧提前 ToolStarted（工具块开始即发，参数尚未
        // 流式生成 → raw_input=Null）与 dispatch 的正式 ToolStarted（参数完整）
        // 同 id 先后到达：只升级 input（raw_input/input_summary/presentation），
        // 不重建卡片——保留 started_at/时长语义，TUI 侧冻结点由"工具卡片
        // 出现"提前到"thinking 真实结束"。
        if let Some(existing) = self
            .tool_cards
            .iter_mut()
            .find(|t| t.tool_id == tool.tool_id)
        {
            if existing.upgrade_input(tool) {
                self.invalidate_cache();
            }
            return;
        }
        if self.committed {
            return;
        }
        self.flush_text_segment();
        let idx = self.tool_cards.len();
        self.segments.push(TurnSegment::Tool { tool_idx: idx });
        let is_agent_launcher = super::subagents::is_agent_launcher_tool(&tool.tool_name);
        self.tool_cards.push(tool);
        if is_agent_launcher {
            self.adopt_pending_subagent_group(idx, self.segments.len() - 1);
        }
        self.active = !self.deactivated;
        self.invalidate_cache();
    }

    /// Finalise an existing running tool card from `"tool-ended"`.
    ///
    /// Returns `true` only when this call transitions the matching card from running
    /// to finished. Unknown and duplicate end events are no-ops.
    pub fn end_tool(
        &mut self,
        tool_id: &str,
        output: String,
        is_error: bool,
        images: Vec<crate::kit::image_view::UploadId>,
        images_omitted: u32,
    ) -> bool {
        self.end_tool_with_images(tool_id, output, is_error, || (images, images_omitted))
    }

    /// Acquire payloads only after both the tool and its running occurrence are verified.
    pub(crate) fn end_tool_with_images(
        &mut self,
        tool_id: &str,
        output: String,
        is_error: bool,
        retain_images: impl FnOnce() -> (Vec<crate::kit::image_view::UploadId>, u32),
    ) -> bool {
        let Some(t) = self.tool_cards.iter_mut().find(|t| t.tool_id == tool_id) else {
            return false;
        };
        if !t.finish(output, is_error, retain_images) {
            return false;
        }
        self.invalidate_cache();
        true
    }

    /// 在 current_turn 内部时序位置注入一条 SystemNote（如 final cache coverage 警告）。
    ///
    /// 有未冻结文本时不打断正在增长的 assistant 消息：note 入队，等当前文本段
    /// 冻结后再落段（否则同一 ACP 消息会被拆成多个气泡，Markdown 上下文断裂）。
    /// 无流式文本时保持立即落段，note 天然位于已产出 AI 内容之后、后续内容之前，
    /// 不再依赖 `flush_current_turn()` 及其 `has_running_subagent` 守卫。
    pub fn push_system_note(&mut self, text: String, level: TuiNoteLevel, content_hash: u64) {
        self.push_system_note_with_standalone(text, level, content_hash, false);
    }

    /// 注入独立展示的系统提示（不折进正文空档过程组），用于压缩状态等本地状态行。
    pub fn push_standalone_system_note(
        &mut self,
        text: String,
        level: TuiNoteLevel,
        content_hash: u64,
    ) {
        self.push_system_note_with_standalone(text, level, content_hash, true);
    }

    fn push_system_note_with_standalone(
        &mut self,
        text: String,
        level: TuiNoteLevel,
        content_hash: u64,
        standalone: bool,
    ) {
        if self.text.len() > self.last_text_flush
            || self.reasoning.len() > self.last_reasoning_flush
        {
            self.pending_notes.push(PendingNote {
                text,
                level,
                content_hash,
                standalone,
            });
            self.active = true;
            self.invalidate_cache();
            return;
        }
        self.flush_text_segment();
        self.segments.push(TurnSegment::SystemNote {
            text,
            level,
            content_hash,
            standalone,
        });
        self.active = true;
        self.invalidate_cache();
    }

    pub(crate) fn push_system_reminder(
        &mut self,
        reminder: crate::kit::tui_render_unit::TuiSystemReminder,
    ) {
        self.flush_text_segment();
        self.segments
            .push(TurnSegment::SystemReminder(Box::new(reminder)));
        self.active = true;
        self.invalidate_cache();
    }

    /// Keep a delivered user prompt after the already visible assistant output
    /// while a running subagent prevents the parent turn from being archived.
    pub(crate) fn push_user_bubble(
        &mut self,
        text: String,
        attachments: Vec<crate::kit::tui_render_unit::UserAttachment>,
        message_id: Option<String>,
    ) {
        self.flush_text_segment();
        self.segments.push(TurnSegment::UserBubble {
            text,
            attachments,
            message_id,
        });
        self.active = true;
        self.invalidate_cache();
    }
}
