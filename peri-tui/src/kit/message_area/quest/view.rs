//! One cell layout for Quest text and mouse actions. The underlying thread is never reordered.

use super::{Expansion, Filter, StateData};
use crate::i18n::{tr, tr_args};
use crate::kit::atoms::ViewModelsSnapshot;
use crate::kit::entry_render_cache::{EntryRenderOptions, RenderEnv};
use crate::kit::message_area::{
    grid::{GridSpec, ZoneTransition},
    render,
    transcript::zone_transition_quest,
};
use crate::kit::quest::{Quote, parse_user, referenced_original, replies};
use crate::kit::retained_bytes::retained_lines_bytes;
use crate::kit::tui_render_unit::{TuiAssistantBubble, TuiRenderUnit, TuiUserBubble};
use peri_theme::theme::ThemeDefinition;
use peri_tui_components::button::{
    ButtonChrome, ButtonSpec, ButtonState, ButtonTone, button_visual,
};
use peri_tui_components::markdown::{MarkdownRenderCache, sanitize_for_terminal, wrap_styled_line};
use peri_tui_components::tabs::TabStyles;
use peri_tui_components::text::{truncate_to_width, wrap_by_width};
use ratatui_kit::ratatui::style::{Modifier, Style};
use ratatui_kit::ratatui::text::{Line, Span};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Action {
    ShowChat(bool),
    Expand(String),
    Filter(Filter),
    Star(String),
    Archive(String),
    Fold(String),
    Reply(Quote),
    Copy(Arc<TuiAssistantBubble>),
}

#[derive(Default, Debug, Clone, PartialEq)]
pub(super) struct Row {
    pub line: Arc<Line<'static>>,
    pub hits: Vec<(u16, u16, Action)>,
    pub owner: Option<String>,
}

impl Row {
    fn for_quest(id: &str) -> Self {
        Self {
            owner: Some(id.to_owned()),
            ..Self::default()
        }
    }

    // Clip before recording the actual painted cell interval. No invisible or zero-width buttons.
    fn add(&mut self, mut span: Span<'static>, width: usize, action: Option<Action>) {
        let x = self.line.width();
        if x >= width {
            return;
        }
        if span.width() > width - x {
            span.content = truncate_to_width(&span.content, width - x).into();
        }
        let end = x + span.width();
        if let Some(action) = action
            && end > x
        {
            self.hits.push((x as u16, end as u16, action));
        }
        Arc::make_mut(&mut self.line).spans.push(span);
    }
}

struct Quest<'a> {
    id: &'a str,
    prompt: Cow<'a, str>,
    posts: Vec<Post<'a>>,
    answers: usize,
    latest: Option<&'a str>,
}

enum Post<'a> {
    FollowUp(&'a str, &'a TuiUserBubble),
    Answer {
        slot: usize,
        body: &'a str,
        source: &'a TuiAssistantBubble,
        tail: bool,
    },
}

fn user_text(text: &str, attachments: usize) -> Cow<'_, str> {
    if attachments == 0 {
        // Text-only history can lose the attachments of an image-only prompt.
        if text.trim().is_empty() {
            return Cow::Owned(tr("quest-no-text"));
        }
        return Cow::Borrowed(text);
    }
    Cow::Owned(tr_args(
        "app-submit-attachments",
        &[
            ("input".into(), text.into()),
            ("count".into(), (attachments as u64).into()),
        ],
    ))
}

pub(super) fn needs_older_history(snapshot: &ViewModelsSnapshot) -> bool {
    !snapshot.items.iter().any(|unit| match unit {
        TuiRenderUnit::TuiUserBubble(user) => parse_user(&user.text).is_some(),
        _ => false,
    })
}

fn group(snapshot: &ViewModelsSnapshot) -> Vec<Quest<'_>> {
    let mut quests: Vec<Quest<'_>> = Vec::new();
    let mut by_id = HashMap::new();
    let mut slot = 0;
    for unit in &snapshot.items {
        match unit {
            TuiRenderUnit::TuiUserBubble(user) => {
                let Some((id, text)) = parse_user(&user.text) else {
                    continue;
                };
                let index = *by_id.entry(id).or_insert(quests.len());
                if index == quests.len() {
                    // A history window may begin at a quoted follow-up. Use its saved excerpt
                    // until paging supplies the actual prompt; never duplicate the follow-up.
                    let (prompt, posts) = match referenced_original(&user.text) {
                        Some(original) => {
                            (Cow::Borrowed(original), vec![Post::FollowUp(text, user)])
                        }
                        None => (user_text(text, user.attachments.len()), Vec::new()),
                    };
                    quests.push(Quest {
                        id,
                        prompt,
                        posts,
                        answers: 0,
                        latest: None,
                    });
                } else {
                    quests[index].posts.push(Post::FollowUp(text, user));
                }
            }
            TuiRenderUnit::TuiAssistantBubble(reply) => {
                let mut parts = replies(&reply.text, reply.started_at.is_some()).peekable();
                while let Some((id, body)) = parts.next() {
                    // Never bind an orphan to a later prompt, even while streaming.
                    let Some(&index) = by_id.get(id) else {
                        continue;
                    };
                    let quest = &mut quests[index];
                    quest.posts.push(Post::Answer {
                        slot,
                        body,
                        source: reply,
                        tail: parts.peek().is_none(),
                    });
                    slot += 1;
                    quest.answers += 1;
                    quest.latest = Some(body);
                }
            }
            _ => {}
        }
    }
    quests
}

// Cache the actual styled Chat rows. Key by projected reply ordinal, verifying
// content and timing before reuse after paging, a rewind or an in-place edit.
const MAX_LAYOUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_ENTRIES: usize = 128;

struct CachedAnswer {
    answer: Arc<TuiAssistantBubble>,
    transition: ZoneTransition,
    lines: Vec<Arc<Line<'static>>>,
    copy: Option<render::CopyButtonInfo>,
    cost: usize,
}

#[derive(Default)]
pub(super) struct Cache {
    layout: Option<(GridSpec, RenderEnv)>,
    finished: HashMap<usize, CachedAnswer>,
    seen: HashMap<String, usize>,
    streaming: MarkdownRenderCache,
    stream_key: Option<(usize, Option<String>, bool)>,
}

impl Cache {
    fn begin(&mut self, grid: GridSpec, env: &RenderEnv) {
        if !self
            .layout
            .as_ref()
            .is_some_and(|(g, e)| *g == grid && env.same_layout(e))
        {
            *self = Self {
                layout: Some((grid, env.clone())),
                seen: std::mem::take(&mut self.seen),
                ..Default::default()
            };
        }
    }
}

struct Layout<'a> {
    width: usize,
    theme: &'a ThemeDefinition,
    rows: Vec<Row>,
    cache: &'a mut Cache,
    previous: HashMap<usize, CachedAnswer>,
    grid: GridSpec,
    env: &'a RenderEnv,
    retained: usize,
    live: bool,
}

fn button(label: &str, theme: &ThemeDefinition) -> Span<'static> {
    let visual = button_visual(
        ButtonSpec {
            label,
            chrome: ButtonChrome::Plain,
            tone: ButtonTone::Secondary,
            state: ButtonState::Normal,
        },
        theme,
    );
    Span::styled(visual.text, visual.style)
}

pub(super) fn toolbar(state: &StateData, width: usize, theme: &ThemeDefinition) -> Row {
    let mut row = Row::default();
    let styles = TabStyles::panel(theme);
    // Both tabs keep the same hit geometry in the accordion and raw Chat.
    // Reserve room for the three filter icons even in a narrow terminal.
    let compact = width < 22;
    for (chat, label, icon) in [(false, "Quest", "Q"), (true, "Chat", "C")] {
        let active = state.chat == chat;
        let span = if width < 9 {
            styles.span(icon, active)
        } else {
            styles.chip(if compact { icon } else { label }, active)
        };
        row.add(span, width, (!active).then_some(Action::ShowChat(chat)));
    }
    if state.chat {
        return row;
    }
    if width >= row.line.width() + 12 {
        row.add(styles.span(" │ ", false), width, None);
    }
    let filter = state.filter;
    let tabs = [
        (Filter::All, tr("quest-all"), "≡"),
        (Filter::Starred, tr("quest-starred"), "★"),
        (Filter::Archived, tr("quest-archived"), "▣"),
    ];
    let remaining = width.saturating_sub(row.line.width());
    let full = tabs
        .iter()
        .map(|(_, name, _)| name.width() + 2)
        .sum::<usize>();
    for (tab, name, icon) in tabs {
        let label = if remaining >= full {
            name.as_str()
        } else {
            icon
        };
        let span = if remaining >= 9 {
            styles.chip(label, tab == filter)
        } else {
            styles.span(icon, tab == filter)
        };
        row.add(span, width, Some(Action::Filter(tab)));
    }
    row
}

impl Layout<'_> {
    fn header(&mut self, q: &Quest<'_>, state: &StateData, expanded: bool) {
        let start = self.rows.len();
        let width = self.width;
        let colors = self.theme.semantic;
        let mark = state.marks.get(q.id).copied().unwrap_or_default();
        let arrow = if expanded { "▾" } else { "▸" };
        let toggle = if expanded {
            Action::Fold(q.id.into())
        } else {
            Action::Expand(q.id.into())
        };
        let star = if mark.starred { "★" } else { "☆" };
        let star_label = if width < 60 {
            format!(" {star} ")
        } else {
            format!(" {star} {} ", tr("quest-star"))
        };
        let mut star_button = button(&star_label, self.theme);
        if mark.starred {
            star_button.style = Style::new()
                .fg(colors.status.warning)
                .add_modifier(Modifier::BOLD);
        }
        let archive_label = tr(if mark.archived {
            "quest-restore"
        } else {
            "quest-archive"
        });
        let archive = button(&format!(" {archive_label} "), self.theme);
        let controls = star_button.width() + archive.width();
        // Preserve unread counts across resizes. Both an automatic and a
        // manual switch can close a task while its reply is streaming.
        let seen = self.cache.seen.entry(q.id.into()).or_insert(q.answers);
        if expanded || q.answers < *seen {
            *seen = q.answers;
        }
        let unread = q.answers - *seen;
        let badge = if unread > 0 {
            format!(
                " · {}",
                tr_args(
                    "quest-unread",
                    &[("count".into(), unread.to_string().into())]
                )
            )
        } else {
            String::new()
        };
        let prefix = format!(" {arrow}{}", " ".repeat(self.grid.gap.into()));
        let count = if unread == 0 && (q.answers > 1 || (!expanded && q.answers == 1)) {
            tr_args(
                "quest-replies",
                &[("count".into(), q.answers.to_string().into())],
            )
        } else {
            String::new()
        };
        let inline = prefix.width() + 10 + controls + badge.width() <= width;
        let show_count = !count.is_empty()
            && inline
            && width >= 60
            && width >= controls + count.width() + badge.width() + 30;
        let controls = controls + if show_count { count.width() + 2 } else { 0 };
        let limit = width.saturating_sub(if inline { controls + 1 } else { 0 });
        let mut row = Row::for_quest(q.id);
        let title_style = Style::new()
            .fg(colors.text.primary)
            .add_modifier(Modifier::BOLD);
        let accent = Style::new().fg(colors.accent).add_modifier(Modifier::BOLD);
        row.add(Span::styled(prefix, accent), limit, None);
        let remaining = limit.saturating_sub(row.line.width() + badge.width());
        let prompt = sanitize_for_terminal(&q.prompt).replace('\t', "    ");
        let first = prompt.split('\n').next().unwrap_or_default();
        let visible = if !expanded {
            truncate_to_width(first, remaining)
        } else {
            peri_tui_components::text::prefix_by_width(first, remaining)
        };
        let consumed = visible.len();
        row.add(Span::styled(visible, title_style), limit, None);
        row.add(Span::styled(badge, accent), limit, None);
        let title_end = if inline { limit } else { width };
        if title_end > 0 {
            row.hits.push((0, title_end as u16, toggle.clone()));
        }
        if !inline {
            self.rows.push(row);
            row = Row::for_quest(q.id);
        }
        row.add(
            Span::raw(" ".repeat(width.saturating_sub(controls + row.line.width()))),
            width,
            None,
        );
        if show_count {
            row.add(
                Span::styled(format!("{count}  "), Style::new().fg(colors.text.muted)),
                width,
                None,
            );
        }
        row.add(star_button, width, Some(Action::Star(q.id.to_owned())));
        row.add(archive, width, Some(Action::Archive(q.id.to_owned())));
        self.rows.push(row);
        if expanded
            && let Some(tail) = prompt.get(consumed..)
            && !tail.is_empty()
        {
            let tail = tail.strip_prefix('\n').unwrap_or(tail);
            let indent = self.grid.cont_prefix_width();
            for line in tail
                .split('\n')
                .flat_map(|part| wrap_by_width(part, self.grid.content_width()))
            {
                let mut row = Row::for_quest(q.id);
                row.add(Span::raw(" ".repeat(indent)), width, None);
                row.add(Span::styled(line, title_style), width, None);
                row.hits.push((0, width as u16, toggle.clone()));
                self.rows.push(row);
            }
            if !inline {
                // Keep the question together when actions need their own row.
                self.rows[start + 1..].rotate_left(1);
            }
        }
        // Paragraph paints only occupied cells. Pad after hit testing so the
        // full header has one surface without making blank space clickable.
        for row in &mut self.rows[start..] {
            let line = Arc::make_mut(&mut row.line);
            line.style = line.style.bg(colors.surface.user);
            let padding = width.saturating_sub(line.width());
            if padding > 0 {
                line.spans.push(Span::raw(" ".repeat(padding)));
            }
        }
    }

    // A Quest owns ordering and controls. Chat still determines typography,
    // Markdown, elapsed times, column widths and transitions between messages.
    fn posts(&mut self, q: &Quest<'_>) -> u16 {
        let mut items = im::Vector::new();
        items.push_back(TuiRenderUnit::TuiUserBubble(TuiUserBubble::new(
            q.prompt.to_string(),
        )));
        let mut slots = Vec::with_capacity(q.answers);
        for post in &q.posts {
            items.push_back(match post {
                Post::FollowUp(text, source) => {
                    let mut user = TuiUserBubble::with_attachments(
                        sanitize_for_terminal(text).replace('\t', "    "),
                        source.attachments.clone(),
                    );
                    user.reminder = None;
                    TuiRenderUnit::TuiUserBubble(user)
                }
                Post::Answer {
                    slot,
                    body,
                    source,
                    tail,
                } => {
                    // Only the tail can grow. Reuse earlier parts while it streams
                    // and show the shared elapsed time just once.
                    let started_at = if *tail { source.started_at } else { None };
                    let duration_ms = if *tail { source.duration_ms } else { None };
                    slots.push(*slot);
                    let cached = self.previous.get(slot).filter(|old| {
                        started_at.is_none()
                            && old.answer.text == *body
                            && old.answer.message_id == source.message_id
                            && old.answer.duration_ms == duration_ms
                    });
                    let answer = if let Some(entry) = cached {
                        entry.answer.clone()
                    } else {
                        self.previous.remove(slot);
                        let mut answer = TuiAssistantBubble {
                            text: sanitize_for_terminal(body).into_owned(),
                            reasoning: None,
                            message_id: source.message_id.clone(),
                            started_at,
                            duration_ms,
                            content_hash: 0,
                        };
                        answer.recompute_hash();
                        Arc::new(answer)
                    };
                    TuiRenderUnit::TuiAssistantBubble(answer)
                }
            });
        }
        // Shared projection: one rule between every pair of adjacent rendered posts
        // (the synthetic title prompt at slot 0 is not a post, so no leading rule).
        // Do this after grouping so a reply arriving from a different Quest never splits this one.
        crate::kit::acp_events::render::insert_quest_dividers(&mut items, 1);
        let mut slots = slots.into_iter();
        for (index, unit) in items.iter().enumerate().skip(1) {
            let transition = zone_transition_quest(&items, index);
            let options = EntryRenderOptions {
                source_blocks: true,
                inline_images: false,
                ..EntryRenderOptions::timeline(transition, None)
            };
            if let TuiRenderUnit::TuiAssistantBubble(answer) = unit {
                let slot = slots.next().expect("one source per projected answer");
                let entry = self
                    .previous
                    .remove(&slot)
                    .filter(|c| c.transition == transition)
                    .unwrap_or_else(|| {
                        let mut fresh = MarkdownRenderCache::default();
                        let markdown = if answer.started_at.is_some() {
                            self.live = true;
                            let key = (slot, answer.message_id.clone(), answer.is_brief());
                            if self.cache.stream_key.as_ref() != Some(&key) {
                                self.cache.streaming = MarkdownRenderCache::default();
                                self.cache.stream_key = Some(key);
                            }
                            &mut self.cache.streaming
                        } else {
                            &mut fresh
                        };
                        let result = render::render_entry(
                            self.env, unit, &self.grid, markdown, None, options,
                        );
                        let cost =
                            retained_lines_bytes(&result.lines).saturating_add(answer.text.len());
                        CachedAnswer {
                            answer: answer.clone(),
                            transition,
                            lines: result.lines.into_iter().map(Arc::new).collect(),
                            copy: result.artifacts.copy_button,
                            cost,
                        }
                    });
                for (i, line) in entry.lines.iter().enumerate() {
                    let mut row = Row::for_quest(q.id);
                    row.line = line.clone();
                    if let Some(button) = &entry.copy
                        && i == button.logical_idx
                    {
                        row.hits
                            .push((button.x_start, button.x_end, Action::Copy(answer.clone())));
                    }
                    self.push_line(row);
                }
                if answer.started_at.is_none()
                    && self.cache.finished.len() < MAX_ENTRIES
                    && entry.cost <= MAX_LAYOUT_BYTES.saturating_sub(self.retained)
                {
                    self.retained += entry.cost;
                    self.cache.finished.insert(slot, entry);
                }
            } else {
                let result = render::render_entry(
                    self.env,
                    unit,
                    &self.grid,
                    &mut MarkdownRenderCache::default(),
                    None,
                    options,
                );
                for line in result.lines {
                    self.push_line(Row {
                        line: Arc::new(line),
                        ..Row::for_quest(q.id)
                    });
                }
            }
        }
        match items.back() {
            Some(TuiRenderUnit::TuiAssistantBubble(a)) if a.is_brief() => {
                self.grid.process_marker_col()
            }
            _ => self.grid.outer,
        }
    }

    fn push_line(&mut self, row: Row) {
        if row.line.width() <= self.width {
            self.rows.push(row);
            return;
        }
        // The toolbar and editor hit map is indexed by physical rows. Reflow
        // oversized fenced lines here so the terminal cannot wrap them again.
        for line in wrap_styled_line(&row.line, self.width) {
            let line = if line.width() > self.width {
                Line::default()
            } else {
                line
            };
            self.rows.push(Row {
                line: Arc::new(line),
                owner: row.owner.clone(),
                ..Default::default()
            });
        }
    }

    fn reply(&mut self, q: &Quest<'_>, indent: u16) {
        let width = self.width;
        let muted = Style::new().fg(self.theme.semantic.text.muted);
        let mut row = Row::for_quest(q.id);
        row.add(
            Span::styled(
                format!(
                    "{}╰{}",
                    " ".repeat(indent.into()),
                    " ".repeat(self.grid.gap.into())
                ),
                muted,
            ),
            width,
            None,
        );
        let label = tr(if crate::kit::quest::DRAFTS.state().read().contains(q.id) {
            "quest-resume"
        } else {
            "quest-reply"
        });
        row.add(
            button(&format!("↩ {label}"), self.theme),
            width,
            Some(Action::Reply(Quote::new(q.id, &q.prompt, q.latest))),
        );
        self.rows.push(row);
    }
}

#[cfg(test)]
pub(super) fn draw(
    snapshot: &ViewModelsSnapshot,
    state: &StateData,
    width: u16,
    theme: &ThemeDefinition,
    cache: &mut Cache,
) -> Vec<Row> {
    let theme = cache
        .layout
        .as_ref()
        .map(|(_, env)| &env.theme)
        .filter(|t| t.as_ref() == theme)
        .cloned()
        .unwrap_or_else(|| Arc::new(theme.clone()));
    draw_grid(
        snapshot,
        state,
        GridSpec::grid_for(width.saturating_add(1)),
        theme,
        cache,
    )
}

pub(super) fn draw_grid(
    snapshot: &ViewModelsSnapshot,
    state: &StateData,
    grid: GridSpec,
    theme: Arc<ThemeDefinition>,
    cache: &mut Cache,
) -> Vec<Row> {
    let env = RenderEnv::capture(theme, crate::kit::atoms::LANG_VERSION.get());
    let theme = env.theme.as_ref();
    let width = usize::from(grid.line_width());
    if width == 0 {
        return vec![Row::default()];
    }
    cache.begin(grid, &env);
    let mut layout = Layout {
        width,
        grid,
        env: &env,
        theme,
        rows: vec![toolbar(state, width, theme)],
        previous: std::mem::take(&mut cache.finished),
        cache,
        retained: 0,
        live: false,
    };
    let mut quests = group(snapshot);
    quests.retain(|q| {
        let mark = state.marks.get(q.id).copied().unwrap_or_default();
        match state.filter {
            Filter::All => !mark.archived,
            Filter::Starred => mark.starred && !mark.archived,
            Filter::Archived => mark.archived,
        }
    });
    let latest = quests.last().map(|q| q.id);
    let active = match &state.expansion {
        Expansion::Closed => None,
        Expansion::Selected(id) if quests.iter().any(|q| q.id == id) => Some(id.as_str()),
        _ => latest,
    };
    let mut quests = quests.into_iter().peekable();
    while let Some(q) = quests.next() {
        let expanded = active == Some(q.id);
        layout.header(&q, state, expanded);
        if expanded {
            let indent = layout.posts(&q);
            if state.filter != Filter::Archived {
                layout.reply(&q, indent);
            }
        }
        if quests.peek().is_some() {
            layout.rows.push(Row::default());
        }
    }
    if layout.rows.len() == 1 {
        let key = match state.filter {
            Filter::All => "quest-empty",
            Filter::Starred => "quest-no-stars",
            Filter::Archived => "quest-no-archive",
        };
        let mut row = Row::default();
        row.add(
            Span::styled(
                format!(" {}", tr(key)),
                Style::new().fg(theme.semantic.text.muted),
            ),
            width,
            None,
        );
        layout.rows.push(row);
    }
    if !layout.live || layout.cache.streaming.retained_bytes() > MAX_LAYOUT_BYTES {
        layout.cache.streaming = MarkdownRenderCache::default();
        layout.cache.stream_key = None;
    }
    layout.rows
}

#[cfg(test)]
#[path = "view_test.rs"]
mod tests;
