use std::mem::Discriminant;
use std::sync::Arc;

use peri_theme::theme::ThemeDefinition;
use ratatui_kit::ratatui::text::Line;

use crate::kit::markdown::MarkdownRenderCache;
use crate::kit::message_area::grid::{GridSpec, ZoneTransition};
use crate::kit::message_area::render::ImageLineInfo;
use crate::kit::message_area::render::InteractionLayout;
use crate::kit::message_area::render::{CopyButtonInfo, EntryArtifacts};
use crate::kit::message_area::selection::{WrappedLineInfo, build_wrap_map};
use crate::kit::tui_render_unit::TuiRenderUnit;
use peri_tui_components::genui::GenUiButtonInfo;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntrySurface {
    Message,
    Detail,
}

/// Render inputs captured by a timeline host before it measures or paints any slots.
/// Window width, slot identity and per-slot transitions belong to the timeline itself.
#[derive(Clone)]
pub(crate) struct RenderEnv {
    pub(crate) theme: Arc<ThemeDefinition>,
    pub(crate) language: u64,
    pub(crate) locale: Arc<str>,
    pub(crate) caps: crate::kit::terminal_caps::TerminalCaps,
    pub(crate) reduced_motion: bool,
    pub(crate) source_scope: Arc<str>,
    pub(crate) frame: u64,
    pub(crate) now: peri_time::Instant,
    // The published elapsed value's observation instant; stable for an unchanged entry.
    sampled_at: peri_time::Instant,
    pub(crate) running_tool_starts:
        Option<Arc<std::collections::HashMap<String, peri_time::Instant>>>,
}

impl RenderEnv {
    pub(crate) fn capture(theme: Arc<ThemeDefinition>, language: u64) -> Self {
        use crate::kit::atoms::{ACTIVE_SESSION_ID, REDUCED_MOTION, TERMINAL_CAPS};
        let now = peri_time::monotonic_now();
        Self {
            theme,
            language,
            locale: crate::i18n::current_language(),
            caps: TERMINAL_CAPS.get(),
            reduced_motion: REDUCED_MOTION.get(),
            source_scope: Arc::from(ACTIVE_SESSION_ID.state().read().as_str()),
            frame: Self::current_frame(),
            now,
            sampled_at: now,
            running_tool_starts: None,
        }
    }

    pub(super) fn running_tool_ms(
        &self,
        card: &crate::kit::tui_render_unit::TuiToolCard,
    ) -> Option<u64> {
        if let Some(start) = self
            .running_tool_starts
            .as_ref()
            .and_then(|starts| starts.get(&card.tool_id))
        {
            return Some(
                u64::try_from(self.now.saturating_duration_since(*start).as_millis())
                    .unwrap_or(u64::MAX),
            );
        }
        let sample = card.running_duration_ms?;
        let delta = u64::try_from(
            self.now
                .saturating_duration_since(self.sampled_at)
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        Some(sample.saturating_add(delta))
    }

    /// Use at an uncached UI boundary or in standalone renderer tests.
    pub(crate) fn current() -> Self {
        Self::capture(
            Arc::clone(&peri_theme::atoms::THEME_ATOM.state().read()),
            crate::kit::atoms::LANG_VERSION.get(),
        )
    }

    pub(crate) fn current_frame() -> u64 {
        peri_time::now_wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis() as u64 / 100)
    }

    /// The child viewport can lay out the same message at a different width.
    /// Length-prefix the owning session so adjacent IDs cannot alias.
    pub(crate) fn for_detail(mut self, instance: &str) -> Self {
        self.source_scope = Arc::from(format!(
            "subagent:{}:{}:{instance}",
            self.source_scope.len(),
            self.source_scope
        ));
        self
    }

    pub(crate) fn mermaid_session(&self) -> &str {
        &self.source_scope
    }

    pub(crate) fn with_locale<T>(&self, render: impl FnOnce() -> T) -> T {
        crate::i18n::with_language(&self.locale, render)
            .expect("captured UI locale belongs to the registry")
    }

    pub(crate) fn same_layout(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.theme, &other.theme)
            && self.language == other.language
            && self.locale == other.locale
            && self.caps == other.caps
            && self.reduced_motion == other.reduced_motion
            && self.source_scope == other.source_scope
    }
}

/// A timeline schedules Mermaid for visible entries. Standalone nested rendering
/// has no viewport scheduler and observes its fences while assembling the entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MermaidMode {
    Peek,
    Schedule,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EntryRenderOptions {
    pub(crate) transition: ZoneTransition,
    pub(crate) frame: Option<u64>,
    pub(crate) mermaid: MermaidMode,
    pub(crate) md_copy: bool,
    /// Surfaces without diagram or GenUI actions display the underlying source.
    pub(crate) source_blocks: bool,
    pub(crate) inline_images: bool,
    pub(crate) image_area_height: u16,
}

impl EntryRenderOptions {
    pub(crate) const fn timeline(transition: ZoneTransition, frame: Option<u64>) -> Self {
        Self {
            transition,
            frame,
            mermaid: MermaidMode::Peek,
            md_copy: true,
            source_blocks: false,
            inline_images: true,
            image_area_height: crate::kit::inline_image::DEFAULT_AREA_HEIGHT,
        }
    }

    pub(crate) const fn nested(md_copy: bool) -> Self {
        Self {
            md_copy,
            mermaid: MermaidMode::Schedule,
            ..Self::timeline(ZoneTransition::None, None)
        }
    }

    pub(crate) const fn with_image_area_height(mut self, height: u16) -> Self {
        self.image_area_height = height;
        self
    }

    #[cfg(test)]
    pub(crate) const fn with_md_copy(mut self, md_copy: bool) -> Self {
        self.md_copy = md_copy;
        self
    }

    #[cfg(test)]
    pub(crate) const fn isolated(transition: ZoneTransition, md_copy: bool) -> Self {
        Self {
            transition,
            inline_images: false,
            ..Self::nested(md_copy)
        }
    }
}

#[derive(Clone)]
pub(crate) struct EntryRenderContext {
    pub(crate) env: RenderEnv,
    pub(crate) surface: EntrySurface,
    pub(crate) occurrence: u64,
    pub(crate) image_area_height: u16,
}

impl EntryRenderContext {
    pub(crate) fn capture(
        theme: Arc<ThemeDefinition>,
        language: u64,
        surface: EntrySurface,
        occurrence: u64,
        image_area_height: u16,
    ) -> Self {
        Self {
            env: RenderEnv::capture(theme, language),
            surface,
            occurrence,
            image_area_height,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryInvalidation {
    None,
    Content,
    Layout,
    Animation,
}

#[derive(Default)]
pub(crate) struct EntryRenderCache {
    hash: Option<u64>,
    variant: Option<Discriminant<TuiRenderUnit>>,
    grid: Option<GridSpec>,
    transition: Option<ZoneTransition>,
    context: Option<EntryRenderContext>,
    frame: u64,
    markdown: MarkdownRenderCache,
    markdown_lines: MarkdownLineCache,
    lines: Arc<Vec<Line<'static>>>,
    pub(crate) artifacts: EntryArtifacts,
    genui_revisions: Vec<(peri_tui_components::genui::GenUiBlockId, u64)>,
    /// 上次渲染时的 Mermaid 预览版本；只有含 Mermaid 的消息需要据此重算。
    preview_revision: Option<u64>,
    has_mermaid: Option<bool>,
    has_inline_image: Option<bool>,
    /// 本次渲染核对过的图片布局印章（编码版本 + H 派生行上限）。
    image_layout_stamp: Option<crate::kit::inline_image::ImageLayoutStamp>,
    /// 本次渲染时每张图片的展示状态；`Transcript::prepare` 用它判断是否真的需要重排。
    image_signature: Vec<crate::kit::inline_image::ImageLayoutSignature>,
}

impl EntryRenderCache {
    pub(crate) fn ensure(
        &mut self,
        vm: &TuiRenderUnit,
        grid: &GridSpec,
        mut context: EntryRenderContext,
        frame: u64,
        transition: ZoneTransition,
    ) -> EntryInvalidation {
        context.env.frame = frame;
        let variant = std::mem::discriminant(vm);
        let identity_changed = self.variant != Some(variant)
            || self.context.as_ref().is_some_and(|previous| {
                previous.occurrence != context.occurrence || previous.surface != context.surface
            });
        let content_changed = identity_changed || self.hash != Some(vm.content_hash());
        if !content_changed && let Some(previous) = &self.context {
            context.env.sampled_at = previous.env.sampled_at;
        }
        if content_changed || self.has_mermaid.is_none() {
            self.has_mermaid = Some(crate::kit::mermaid::vm_might_have_mermaid(vm));
        }
        let preview_revision = if self.has_mermaid == Some(true) {
            crate::kit::mermaid::message_revision_for_vm(context.env.mermaid_session(), vm)
        } else {
            None
        };
        let preview_changed = self.preview_revision != preview_revision;
        // 内联图片完成会改变消息行高；只让可能含图片的消息跟随版本重建。
        if content_changed || self.has_inline_image.is_none() {
            self.has_inline_image = Some(crate::kit::inline_image::vm_may_have_image(vm));
        }
        let image_stamp = (self.has_inline_image == Some(true))
            .then(|| crate::kit::inline_image::layout_stamp(context.image_area_height));
        let image_stamp_changed = image_stamp.is_some() && self.image_layout_stamp != image_stamp;
        // 转场翻转（相邻 entry 的起止 zone 变化，§6）改变本 slot 的入口台阶行——
        // 按 Layout 级重渲染本 slot，不牵动其他 slot 的缓存。
        let layout_changed = self.grid != Some(*grid)
            || self.transition != Some(transition)
            || self
                .context
                .as_ref()
                .is_none_or(|previous| !previous.env.same_layout(&context.env))
            || self.genui_state_changed()
            || preview_changed
            || image_stamp_changed;
        let period = vm.animation_period_frames();
        let animated = period != 0 && self.frame / period != frame / period;
        let invalidation = if content_changed {
            EntryInvalidation::Content
        } else if layout_changed {
            EntryInvalidation::Layout
        } else if animated {
            EntryInvalidation::Animation
        } else {
            return EntryInvalidation::None;
        };
        if identity_changed {
            self.markdown = MarkdownRenderCache::default();
        }
        if layout_changed || identity_changed {
            self.markdown_lines = MarkdownLineCache::default();
        }
        // Geometry, actions and scheduling are identical in both timeline hosts.
        let options = EntryRenderOptions::timeline(transition, Some(frame))
            .with_image_area_height(context.image_area_height);
        if invalidation == EntryInvalidation::Animation
            && let TuiRenderUnit::TuiAssistantBubble(bubble) = vm
        {
            // Only elapsed time changes. Leave stable Markdown and the wrap map in place.
            if let Some(reasoning) = bubble.reasoning.as_ref().filter(|entry| entry.is_running)
                && let Some(index) =
                    crate::kit::message_area::render::running_header_index(&self.lines)
                && let Some(header) = Arc::make_mut(&mut self.lines).get_mut(index)
            {
                *header = crate::kit::message_area::render::render_running_reasoning_header(
                    &context.env,
                    reasoning,
                    grid,
                );
            }
        } else {
            let stable = (invalidation != EntryInvalidation::Animation).then(|| {
                self.markdown_lines.stable_start = None;
                &mut self.markdown_lines
            });
            let rendered = crate::kit::message_area::render::render_entry(
                &context.env,
                vm,
                grid,
                &mut self.markdown,
                stable,
                options,
            );
            self.lines = Arc::new(rendered.lines);
            self.artifacts = rendered.artifacts;
        }
        self.genui_revisions = self
            .markdown_lines
            .genui_blocks
            .iter()
            .copied()
            .chain(
                self.artifacts
                    .genui_buttons
                    .iter()
                    .filter_map(|button| button.block),
            )
            .map(|id| (id, crate::kit::genui::view_state::block_revision(id)))
            .collect();
        if invalidation != EntryInvalidation::Animation {
            // 逐帧动画不改变图片几何；此时不必重新扫描整条消息。
            self.image_layout_stamp = image_stamp;
            self.image_signature = if self.has_inline_image == Some(true) {
                let content_cols = u16::try_from(grid.content_width()).unwrap_or(u16::MAX);
                let process_cols = u16::try_from(grid.process_content_width()).unwrap_or(u16::MAX);
                crate::kit::inline_image::vm_image_signature(
                    vm,
                    content_cols,
                    process_cols,
                    context.image_area_height,
                )
            } else {
                Vec::new()
            };
        }
        self.hash = Some(vm.content_hash());
        self.variant = Some(variant);
        self.grid = Some(*grid);
        self.transition = Some(transition);
        // The surface retains its current bounded live timers. Individual cached entries
        // only need the sampling instant; keeping older timer maps would retain prior publications.
        context.env.running_tool_starts = None;
        self.context = Some(context);
        self.frame = frame;
        self.preview_revision = preview_revision;
        invalidation
    }

    #[must_use]
    pub(crate) fn preview_revision(&self) -> Option<u64> {
        self.preview_revision
    }

    #[must_use]
    pub(crate) fn has_mermaid(&self) -> Option<bool> {
        self.has_mermaid
    }

    #[must_use]
    pub(crate) fn has_inline_image(&self) -> Option<bool> {
        self.has_inline_image
    }

    #[must_use]
    pub(crate) fn image_layout_stamp(&self) -> Option<crate::kit::inline_image::ImageLayoutStamp> {
        self.image_layout_stamp
    }

    #[must_use]
    pub(crate) fn image_signature(&self) -> &[crate::kit::inline_image::ImageLayoutSignature] {
        &self.image_signature
    }

    #[must_use]
    pub(crate) fn image_anchors(&self) -> &[crate::kit::message_area::render::ImageAnchor] {
        &self.artifacts.image_anchors
    }

    /// 记录一次「已核对、几何未变」的印章，避免下一帧重复扫描图片。
    pub(crate) fn note_image_layout_checked(
        &mut self,
        stamp: crate::kit::inline_image::ImageLayoutStamp,
    ) {
        self.image_layout_stamp = Some(stamp);
    }

    /// 布局需要重建（图片实际尺寸/展示状态变化）：下一次渲染必须重新核对。
    pub(crate) fn invalidate_image_layout(&mut self) {
        self.image_layout_stamp = None;
    }

    #[must_use]
    pub(crate) fn mermaid_fences(&self) -> &[crate::kit::mermaid::FenceSpan] {
        &self.artifacts.mermaid_fences
    }

    /// 展开组的成员标题命中表（非组槽位恒为空）。
    #[must_use]
    pub(crate) fn fold_hits(&self) -> &Arc<Vec<(usize, crate::kit::tui_render_unit::FoldKey)>> {
        &self.artifacts.fold_hits
    }

    #[must_use]
    pub(crate) fn lines(&self) -> &Arc<Vec<Line<'static>>> {
        &self.lines
    }

    /// 上次渲染所用的过程区转场形态——transcript 据此判断转场翻转（§6）。
    pub(crate) fn transition(&self) -> Option<ZoneTransition> {
        self.transition
    }

    #[must_use]
    pub(crate) fn markdown_lines(&self) -> &MarkdownLineCache {
        &self.markdown_lines
    }

    pub(crate) fn line(&self, index: usize) -> Option<&Line<'static>> {
        if let Some(start) = self.markdown_lines.stable_start
            && index >= start
        {
            let local = index - start;
            let chunk = self
                .markdown_lines
                .prefix
                .partition_point(|offset| *offset <= local)
                .saturating_sub(1);
            if let Some(lines) = self.markdown_lines.stable.get(chunk) {
                return lines.lines.get(local - self.markdown_lines.prefix[chunk]);
            }
        }
        self.lines.get(index)
    }

    pub(crate) fn copy_button(&self) -> Option<&CopyButtonInfo> {
        self.artifacts.copy_button.as_ref()
    }

    pub(crate) fn interaction(&self) -> Option<&InteractionLayout> {
        self.artifacts.interaction.as_ref()
    }

    #[must_use]
    pub(crate) fn image_lines(&self) -> &[ImageLineInfo] {
        &self.artifacts.image_lines
    }

    pub(crate) fn has_genui_state(&self) -> bool {
        !self.genui_revisions.is_empty()
    }

    pub(crate) fn genui_state_changed(&self) -> bool {
        self.genui_revisions
            .iter()
            .any(|&(id, revision)| crate::kit::genui::view_state::block_revision(id) != revision)
    }

    pub(crate) fn genui_buttons(&self) -> &[GenUiButtonInfo] {
        &self.artifacts.genui_buttons
    }

    pub(crate) fn build_wrap_map(&self, width: u16) -> (usize, Vec<WrappedLineInfo>) {
        self.markdown_lines.build_slot_wrap_map(&self.lines, width)
    }

    pub(crate) fn evict(&mut self) {
        // 冷历史仍保留小型版本键，状态改变后才能修正其高度，避免滚动索引沿用旧布局。
        let genui_revisions = std::mem::take(&mut self.genui_revisions);
        *self = Self::default();
        self.genui_revisions = genui_revisions;
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        let mut seen = crate::kit::retained_bytes::SeenAllocations::default();
        self.markdown.retained_bytes()
            + crate::kit::retained_bytes::retained_arc_lines_bytes(&self.lines, &mut seen)
            + self.markdown_lines.retained_bytes_with(&mut seen)
            + self.genui_revisions.capacity()
                * std::mem::size_of::<(peri_tui_components::genui::GenUiBlockId, u64)>()
            + self.markdown_lines.genui_blocks.capacity()
                * std::mem::size_of::<peri_tui_components::genui::GenUiBlockId>()
            + self.artifacts.genui_buttons.capacity() * std::mem::size_of::<GenUiButtonInfo>()
            + self
                .artifacts
                .genui_buttons
                .iter()
                .map(|button| {
                    button.label.capacity()
                        + button.action.retained_bytes()
                        + button.parsed.as_ref().map_or(0, |parsed| {
                            seen.account_arc_with(parsed, || parsed.retained_bytes())
                        })
                })
                .sum::<usize>()
            + self.artifacts.image_anchors.capacity()
                * std::mem::size_of::<crate::kit::message_area::render::ImageAnchor>()
            + self.artifacts.image_lines.capacity() * std::mem::size_of::<ImageLineInfo>()
            + self
                .artifacts
                .image_lines
                .iter()
                .map(ImageLineInfo::retained_metadata_bytes)
                .sum::<usize>()
            + retained_fences(
                &self.artifacts.mermaid_fences,
                self.artifacts.mermaid_fences.capacity(),
                &mut seen,
            )
            + self.artifacts.fold_hits.capacity()
                * std::mem::size_of::<(usize, crate::kit::tui_render_unit::FoldKey)>()
            + self
                .artifacts
                .interaction
                .as_ref()
                .map(|layout| {
                    layout.option_rows.capacity() * std::mem::size_of::<usize>()
                        + layout.option_cols.capacity() * std::mem::size_of::<Option<(u16, u16)>>()
                })
                .unwrap_or(0)
    }
}

fn retained_fences(
    fences: &[crate::kit::mermaid::FenceSpan],
    capacity: usize,
    seen: &mut crate::kit::retained_bytes::SeenAllocations,
) -> usize {
    let mut bytes = capacity * size_of::<crate::kit::mermaid::FenceSpan>();
    for span in fences {
        bytes += span.key.message.session_id.capacity();
        if let crate::kit::markdown::MermaidMessageRef::Persistent(id) = &span.key.message.message {
            bytes += id.capacity();
        }
        bytes += seen.account_arc_with(&span.fence, || {
            let fence = span.fence.as_ref();
            size_of_val(fence)
                + fence.language.capacity()
                + fence.info.capacity()
                + fence.opening_line.capacity()
                + fence.raw.capacity()
                + fence.source.capacity()
        });
    }
    bytes
}

#[derive(Clone)]
pub(crate) struct MarkdownLineChunk {
    pub(crate) identity: usize,
    pub(crate) lines: Arc<Vec<Line<'static>>>,
    pub(crate) wrap_map: Arc<Vec<WrappedLineInfo>>,
    pub(crate) visual_rows: usize,
    /// 本 chunk 行内的 Mermaid 围栏（局部逻辑行范围）。
    fences: Vec<crate::kit::mermaid::FenceSpan>,
}

#[derive(Clone, Default)]
pub(crate) struct MarkdownLineCache {
    pub(crate) width: u16,
    pub(crate) stable_start: Option<usize>,
    pub(crate) stable: Vec<MarkdownLineChunk>,
    pub(crate) genui_ranges: Vec<std::ops::Range<usize>>,
    pub(crate) genui_blocks: Vec<peri_tui_components::genui::GenUiBlockId>,
    prefix: Vec<usize>,
}

impl MarkdownLineCache {
    #[cfg(test)]
    pub(crate) fn retain_and_wrap(&mut self, width: u16, chunks: Vec<(usize, Vec<Line<'static>>)>) {
        let chunks = chunks
            .into_iter()
            .map(|(identity, lines)| (identity, lines, Vec::new()))
            .collect();
        self.retain_and_wrap_with_fences(width, chunks);
    }

    /// 稳定块重建时同时保留其中围栏的局部行范围；块命中缓存时范围随块复用。
    pub(crate) fn retain_and_wrap_with_fences(
        &mut self,
        width: u16,
        chunks: Vec<(
            usize,
            Vec<Line<'static>>,
            Vec<crate::kit::mermaid::FenceSpan>,
        )>,
    ) {
        if self.width != width {
            self.stable.clear();
            self.width = width;
        }
        let chunk_count = chunks.len();
        {
            let iteration_items = chunks.into_iter().enumerate();
            for (index, (identity, lines, fences)) in iteration_items {
                if self
                    .stable
                    .get(index)
                    .is_some_and(|cached| cached.identity == identity)
                {
                    continue;
                }
                self.stable.truncate(index);
                let lines = Arc::new(lines);
                let (_, wrap_map) = build_wrap_map(&lines, width);
                let visual_rows = wrap_map.last().map(|entry| entry.visual_end).unwrap_or(0);
                self.stable.push(MarkdownLineChunk {
                    identity,
                    lines,
                    wrap_map: Arc::new(wrap_map),
                    visual_rows,
                    fences,
                });
            }
        }
        self.stable.truncate(chunk_count);
        self.prefix.clear();
        self.prefix.push(0);
        for chunk in &self.stable {
            self.prefix.push(
                self.prefix
                    .last()
                    .copied()
                    .expect("the prefix table starts with zero before chunk lengths are appended")
                    .saturating_add(chunk.lines.len()),
            );
        }
    }

    pub(crate) fn stable_overlay(&self) -> Option<(usize, Vec<Arc<Vec<Line<'static>>>>)> {
        Some((
            self.stable_start?,
            self.stable
                .iter()
                .map(|chunk| Arc::clone(&chunk.lines))
                .collect(),
        ))
    }

    /// 稳定块里的围栏，逻辑行范围换算到整条消息。
    #[must_use]
    pub(crate) fn stable_fences(&self) -> Vec<crate::kit::mermaid::FenceSpan> {
        let Some(stable_start) = self.stable_start else {
            return Vec::new();
        };
        let mut fences = Vec::new();
        for (index, chunk) in self.stable.iter().enumerate() {
            let Some(chunk_start) = self.prefix.get(index) else {
                continue;
            };
            let offset = stable_start.saturating_add(*chunk_start);
            fences.extend(chunk.fences.iter().map(|fence| fence.shifted(offset)));
        }
        fences
    }

    pub(crate) fn build_slot_wrap_map(
        &self,
        lines: &[Line<'static>],
        width: u16,
    ) -> (usize, Vec<WrappedLineInfo>) {
        let Some(stable_start) = self.stable_start.filter(|_| !self.stable.is_empty()) else {
            return build_wrap_map(lines, width);
        };
        let stable_len = self
            .stable
            .iter()
            .map(|chunk| chunk.lines.len())
            .sum::<usize>();
        if stable_start.saturating_add(stable_len) > lines.len() {
            return build_wrap_map(lines, width);
        }
        let (mut visual_rows, mut result) = build_wrap_map(&lines[..stable_start], width);
        let mut logical_offset = stable_start;
        for chunk in &self.stable {
            // 实际绘制宽度可能在 tracker 收敛帧与 grid 宽度不同。
            // 稳定区的主 lines 只有占位行，必须从 chunk 正文重新测量。
            let measured;
            let (chunk_rows, chunk_map) = if self.width == width {
                (chunk.visual_rows, chunk.wrap_map.as_slice())
            } else {
                measured = build_wrap_map(&chunk.lines, width);
                (measured.0, measured.1.as_slice())
            };
            result.extend(chunk_map.iter().cloned().map(|mut entry| {
                entry.logical_idx += logical_offset;
                entry.visual_start += visual_rows;
                entry.visual_end += visual_rows;
                entry
            }));
            logical_offset += chunk.lines.len();
            visual_rows += chunk_rows;
        }
        let (tail_rows, tail_map) = build_wrap_map(&lines[logical_offset..], width);
        result.extend(tail_map.into_iter().map(|mut entry| {
            entry.logical_idx += logical_offset;
            entry.visual_start += visual_rows;
            entry.visual_end += visual_rows;
            entry
        }));
        (visual_rows + tail_rows, result)
    }

    fn retained_bytes_with(&self, seen: &mut crate::kit::retained_bytes::SeenAllocations) -> usize {
        self.stable.capacity() * std::mem::size_of::<MarkdownLineChunk>()
            + self.prefix.capacity() * std::mem::size_of::<usize>()
            + self.genui_ranges.capacity() * std::mem::size_of::<std::ops::Range<usize>>()
            + self
                .stable
                .iter()
                .map(|chunk| {
                    crate::kit::retained_bytes::retained_arc_lines_bytes(&chunk.lines, seen)
                        + retained_fences(&chunk.fences, chunk.fences.capacity(), seen)
                        + chunk.wrap_map.capacity() * std::mem::size_of::<WrappedLineInfo>()
                })
                .sum::<usize>()
    }
}

#[cfg(test)]
#[path = "entry_render_cache/test.rs"]
mod tests;
