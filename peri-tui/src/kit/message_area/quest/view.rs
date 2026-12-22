//! One cell layout for Quest text and mouse actions. The underlying thread is never reordered.

use super::{Filter, StateData};
use crate::i18n::{tr, tr_args};
use crate::kit::atoms::ViewModelsSnapshot;
use crate::kit::quest::{Quote, parse_agent, parse_user, referenced_original};
use crate::kit::retained_bytes::retained_lines_bytes;
use crate::kit::tui_render_unit::TuiRenderUnit;
use peri_theme::bridge::ThemeDefinitionExt;
use peri_theme::theme::ThemeDefinition;
use peri_tui_components::button::{
    ButtonChrome, ButtonSpec, ButtonState, ButtonTone, button_visual,
};
use peri_tui_components::markdown::{
    self, MarkdownRenderCache, MarkdownSegment, sanitize_for_terminal,
};
use peri_tui_components::tabs::TabStyles;
use peri_tui_components::text::{truncate_to_width, wrap_by_width};
use peri_tui_components::textarea::{
    TextAreaRenderOptions, TextAreaStyles, render_multiline_with_cursor,
};
use ratatui_kit::ratatui::style::{Modifier, Style};
use ratatui_kit::ratatui::text::{Line, Span};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Action {
    Filter(Filter),
    Star(String),
    Archive(String),
    Fold(String, usize),
    Reply(Quote),
    Cursor(usize),
    Send,
    Cancel,
}

#[derive(Default, Debug, Clone, PartialEq)]
pub(super) struct Row {
    pub line: Line<'static>,
    pub hits: Vec<(u16, u16, Action)>,
    pub owner: Option<String>,
    pub cursor: bool,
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
        self.line.spans.push(span);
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
    FollowUp(Cow<'a, str>),
    Answer { body: &'a str, streaming: bool },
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

fn group(snapshot: &ViewModelsSnapshot) -> Vec<Quest<'_>> {
    let mut quests: Vec<Quest<'_>> = Vec::new();
    let mut by_id = HashMap::new();
    for unit in &snapshot.items {
        match unit {
            TuiRenderUnit::TuiUserBubble(user) => {
                let Some((id, text)) = parse_user(&user.text) else {
                    continue;
                };
                let text = user_text(text, user.attachments.len());
                let index = *by_id.entry(id).or_insert(quests.len());
                if index == quests.len() {
                    // A history window may begin at a quoted follow-up. Use its saved excerpt
                    // until paging supplies the actual prompt; never duplicate the follow-up.
                    let (prompt, posts) = match referenced_original(&user.text) {
                        Some(original) => (Cow::Borrowed(original), vec![Post::FollowUp(text)]),
                        None => (text, Vec::new()),
                    };
                    quests.push(Quest {
                        id,
                        prompt,
                        posts,
                        answers: 0,
                        latest: None,
                    });
                } else {
                    quests[index].posts.push(Post::FollowUp(text));
                }
            }
            TuiRenderUnit::TuiAssistantBubble(reply) => {
                let Some((id, body)) = parse_agent(&reply.text) else {
                    continue;
                };
                // An orphan stays invisible even if a later prompt happens to introduce that ID.
                let Some(&index) = by_id.get(id) else {
                    continue;
                };
                let quest = &mut quests[index];
                quest.posts.push(Post::Answer {
                    body,
                    streaming: reply.started_at.is_some(),
                });
                quest.answers += 1;
                quest.latest = Some(body);
            }
            _ => {}
        }
    }
    quests
}

// Keep only the currently drawn replies. Exact source keys avoid reusing layout for an edited
// message, a reused provider ID, or another occurrence with a colliding content hash.
const MAX_LAYOUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_ENTRIES: usize = 128;

#[derive(Default)]
pub(super) struct Cache {
    layout: Option<(usize, ThemeDefinition, Arc<str>)>,
    finished: HashMap<String, Vec<Line<'static>>>,
    streaming: MarkdownRenderCache,
}

impl Cache {
    fn begin(&mut self, width: usize, theme: &ThemeDefinition) {
        let lang = crate::i18n::current_language();
        if !self
            .layout
            .as_ref()
            .is_some_and(|(w, t, l)| *w == width && t == theme && *l == lang)
        {
            self.layout = Some((width, theme.clone(), lang));
            self.finished.clear();
            self.streaming = MarkdownRenderCache::default();
        }
    }
}

fn plain(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    sanitize_for_terminal(text)
        .split('\n')
        .flat_map(|part| wrap_by_width(&part.replace('\t', "    "), width))
        .map(|part| Line::styled(part, style))
        .collect()
}

fn markdown_lines(
    body: &str,
    width: usize,
    theme: &ThemeDefinition,
    streaming: bool,
    cache: &mut MarkdownRenderCache,
) -> Vec<Line<'static>> {
    let body = sanitize_for_terminal(body);
    let base = theme.component.markdown.text;
    let parse = if streaming {
        markdown::parse_markdown_chunks_cached_with_colors
    } else {
        markdown::parse_markdown_terminal_with_colors
    };
    let rendered = parse(theme.into(), &body, width, theme.to_palette(), base, cache);
    let mut lines = Vec::new();
    for segment in rendered.segments() {
        match segment {
            MarkdownSegment::Text(text) => lines.extend_from_slice(text),
            MarkdownSegment::Table(table) => {
                lines.extend(markdown::table_data_to_lines_with_theme(
                    table, width, theme,
                ));
            }
            // These are read-only representations. No click handler from Chat owns this layout.
            MarkdownSegment::Image(image) => lines.extend_from_slice(&image.lines),
            MarkdownSegment::Mermaid(source) => lines.extend_from_slice(&source.lines),
            MarkdownSegment::GenUi(ui) => {
                lines.extend(plain(&ui.source, width, Style::new().fg(base)))
            }
        }
    }
    lines
}

struct Layout<'a> {
    width: usize,
    theme: &'a ThemeDefinition,
    rows: Vec<Row>,
    cache: &'a mut Cache,
    previous: HashMap<String, Vec<Line<'static>>>,
    retained: usize,
    live: bool,
}

fn button(label: &str, primary: bool, theme: &ThemeDefinition) -> Span<'static> {
    let visual = button_visual(
        ButtonSpec {
            label,
            chrome: if primary {
                ButtonChrome::Filled
            } else {
                ButtonChrome::Plain
            },
            tone: if primary {
                ButtonTone::Primary
            } else {
                ButtonTone::Secondary
            },
            state: ButtonState::Normal,
        },
        theme,
    );
    Span::styled(visual.text, visual.style)
}

fn toolbar(filter: Filter, width: usize, theme: &ThemeDefinition) -> Row {
    let tabs = [
        (Filter::All, tr("quest-all"), "≡"),
        (Filter::Starred, tr("quest-starred"), "★"),
        (Filter::Archived, tr("quest-archived"), "▣"),
    ];
    let mut row = Row::default();
    let styles = TabStyles::panel(theme);
    let full = tabs
        .iter()
        .map(|(_, name, _)| name.width() + 2)
        .sum::<usize>();
    if width >= full + 10 {
        row.add(
            Span::styled(
                " Quest   ",
                Style::new()
                    .fg(theme.semantic.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            width,
            None,
        );
    }
    for (tab, name, icon) in tabs {
        let label = if width >= full { name.as_str() } else { icon };
        let span = if width >= 9 {
            styles.chip(label, tab == filter)
        } else {
            styles.span(icon, tab == filter)
        };
        row.add(span, width, Some(Action::Filter(tab)));
    }
    row
}

impl Layout<'_> {
    fn header(&mut self, q: &Quest<'_>, state: &StateData) {
        let width = self.width;
        let colors = self.theme.semantic;
        let mark = state.marks.get(q.id).copied().unwrap_or_default();
        let folded = state.folded.get(q.id);
        let arrow = if folded.is_some() { "▸" } else { "▾" };
        let star = if mark.starred { "★" } else { "☆" };
        let star_label = if width < 52 {
            format!(" {star} ")
        } else {
            format!(" {star} {} ", tr("quest-star"))
        };
        let mut star_button = button(&star_label, false, self.theme);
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
        let archive = button(&format!(" {archive_label} "), false, self.theme);
        let controls = star_button.width() + archive.width();
        let unread = folded.map_or(0, |old| q.answers.saturating_sub(*old));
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
        // Keep the full protocol ID in every action. Only the display label is abbreviated.
        let label = if q.id.len() > 7 {
            format!("Q…{}", &q.id[q.id.len() - 4..])
        } else {
            q.id.to_owned()
        };
        let prefix = format!(" {arrow} {label}  ");
        let inline = prefix.width() + 10 + controls + badge.width() <= width;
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
        let visible = if folded.is_some() {
            truncate_to_width(first, remaining)
        } else {
            peri_tui_components::text::prefix_by_width(first, remaining)
        };
        let consumed = visible.len();
        row.add(Span::styled(visible, title_style), limit, None);
        row.add(Span::styled(badge, accent), limit, None);
        if width > 0 {
            row.hits.push((
                0,
                row.line.width() as u16,
                Action::Fold(q.id.to_owned(), q.answers),
            ));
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
        row.add(star_button, width, Some(Action::Star(q.id.to_owned())));
        row.add(archive, width, Some(Action::Archive(q.id.to_owned())));
        self.rows.push(row);
        if folded.is_none()
            && let Some(tail) = prompt.get(consumed..)
            && !tail.is_empty()
        {
            let tail = tail.strip_prefix('\n').unwrap_or(tail);
            self.body(
                q.id,
                "",
                plain(tail, self.width.saturating_sub(4).max(1), title_style),
                false,
            );
        }
    }

    fn body(&mut self, id: &str, label: &str, lines: Vec<Line<'static>>, assistant: bool) {
        let colors = self.theme.semantic;
        let role = if assistant {
            colors.accents.assistant
        } else {
            colors.accents.user
        };
        let mut first = true;
        for line in lines {
            // Tables and fenced source can exceed their requested width. Reflow rather than
            // silently clipping data or letting the underlying Text widget move hit targets.
            let width = self
                .width
                .saturating_sub(if label.is_empty() { 4 } else { 9 })
                .max(1);
            let visual = if line.width() > width {
                plain(
                    &line.to_string(),
                    width,
                    Style::new().fg(colors.text.primary),
                )
            } else {
                vec![line]
            };
            for visual_line in visual {
                let mut row = Row::for_quest(id);
                row.add(
                    Span::styled(" │  ", Style::new().fg(colors.border.dim)),
                    self.width,
                    None,
                );
                if !label.is_empty() {
                    let role_text = if first { label } else { "" };
                    let space = " ".repeat(5_usize.saturating_sub(role_text.width()));
                    row.add(
                        Span::styled(
                            format!("{role_text}{space}"),
                            Style::new().fg(role).add_modifier(Modifier::BOLD),
                        ),
                        self.width,
                        None,
                    );
                }
                for span in visual_line.spans {
                    let style = visual_line.style.patch(span.style);
                    row.add(span.style(style), self.width, None);
                }
                self.rows.push(row);
                first = false;
            }
        }
    }

    fn answer(&mut self, body: &str, streaming: bool) -> Vec<Line<'static>> {
        let width = self.width.saturating_sub(9).max(1);
        if streaming {
            self.live = true;
            return markdown_lines(body, width, self.theme, true, &mut self.cache.streaming);
        }
        if let Some(lines) = self.cache.finished.get(body) {
            return lines.clone();
        }
        let lines = self.previous.remove(body).unwrap_or_else(|| {
            markdown_lines(
                body,
                width,
                self.theme,
                false,
                &mut MarkdownRenderCache::default(),
            )
        });
        let cost = retained_lines_bytes(&lines).saturating_add(body.len());
        if self.cache.finished.len() < MAX_ENTRIES
            && cost <= MAX_LAYOUT_BYTES.saturating_sub(self.retained)
        {
            self.retained += cost;
            self.cache.finished.insert(body.to_owned(), lines.clone());
        }
        lines
    }

    fn reply(&mut self, q: &Quest<'_>, state: &StateData) {
        let width = self.width;
        let muted = Style::new().fg(self.theme.semantic.text.muted);
        let mut row = Row::for_quest(q.id);
        row.add(Span::styled(" ╰  ", muted), width, None);
        let draft = state.drafts.get(q.id);
        if let Some(draft) = draft
            && state.editing.as_deref() == Some(q.id)
        {
            let quote = draft
                .quote
                .answer
                .as_deref()
                .unwrap_or(&draft.quote.original);
            let preview = sanitize_for_terminal(quote).replace(['\n', '\t'], " ");
            row.add(Span::styled(format!("↪ {preview}"), muted), width, None);
            self.rows.push(row);

            let input = &draft.input;
            let cols = editor_width(width as u16);
            let styles = TextAreaStyles::from_theme(self.theme);
            let placeholder = truncate_to_width(&tr("quest-draft"), cols.saturating_sub(1));
            let lines = render_multiline_with_cursor(TextAreaRenderOptions {
                text: &input.text,
                cursor: input.cursor,
                selection_range: input.selection_range(),
                placeholder: Some(&placeholder),
                styles,
                max_width: cols,
                viewport_height: 5,
                show_cursor: true,
            });
            let wrapped = peri_tui_components::textarea::wrap_text(&input.text, input.cursor, cols);
            let (start, _) = peri_tui_components::textarea::viewport_window(
                wrapped.total_visual_rows,
                wrapped.cursor_visual_row,
                5,
            );
            for (index, line) in lines.into_iter().enumerate() {
                let mut editor = Row::for_quest(q.id);
                editor.cursor = line.spans.iter().any(|s| s.style == styles.cursor);
                editor.add(
                    Span::styled("  › ", Style::new().fg(self.theme.semantic.accent)),
                    width,
                    None,
                );
                for span in line.spans {
                    editor.add(span, width, None);
                }
                if let Some(source) = wrapped.visual_lines.get(start + index) {
                    // The caret uses character offsets, the mouse uses terminal cells.
                    let mut x = 4;
                    for (index, ch) in source.text.chars().enumerate() {
                        let end = (x + unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0))
                            .min(width);
                        if end > x {
                            editor.hits.push((
                                x as u16,
                                end as u16,
                                Action::Cursor(source.char_range.0 + index),
                            ));
                        }
                        x = end;
                    }
                    if x < width {
                        editor.hits.push((
                            x as u16,
                            width as u16,
                            Action::Cursor(source.char_range.1),
                        ));
                    }
                }
                self.rows.push(editor);
            }
            let mut controls = Row::for_quest(q.id);
            controls.add(Span::raw("    "), width, None);
            controls.add(
                button(&tr("quest-send"), true, self.theme),
                width,
                Some(Action::Send),
            );
            controls.add(Span::raw("  "), width, None);
            controls.add(
                button(&tr("quest-cancel"), false, self.theme),
                width,
                Some(Action::Cancel),
            );
            self.rows.push(controls);
        } else {
            let saved = draft.filter(|d| !d.input.is_empty());
            let label = tr(if saved.is_some() {
                "quest-resume"
            } else {
                "quest-reply"
            });
            let quote = saved.map_or_else(
                || Quote::new(q.id, &q.prompt, q.latest),
                |d| d.quote.clone(),
            );
            row.add(
                button(&format!("↩ {label}"), false, self.theme),
                width,
                Some(Action::Reply(quote)),
            );
            self.rows.push(row);
        }
    }
}

pub(super) fn editor_width(width: u16) -> usize {
    usize::from(width.saturating_sub(5).max(1))
}

pub(super) fn draw(
    snapshot: &ViewModelsSnapshot,
    state: &StateData,
    width: u16,
    theme: &ThemeDefinition,
    cache: &mut Cache,
) -> Vec<Row> {
    let width = usize::from(width);
    cache.begin(width, theme);
    let mut layout = Layout {
        width,
        theme,
        rows: vec![toolbar(state.filter, width, theme)],
        previous: std::mem::take(&mut cache.finished),
        cache,
        retained: 0,
        live: false,
    };
    for q in group(snapshot) {
        let mark = state.marks.get(q.id).copied().unwrap_or_default();
        let visible = match state.filter {
            Filter::All => !mark.archived,
            Filter::Starred => mark.starred && !mark.archived,
            Filter::Archived => mark.archived,
        };
        if !visible {
            continue;
        }
        if layout.rows.len() > 1 {
            layout.rows.push(Row::default());
        }
        layout.header(&q, state);
        if state.folded.contains_key(q.id) {
            continue;
        }
        for post in &q.posts {
            match post {
                Post::FollowUp(text) => {
                    let lines = plain(
                        text,
                        width.saturating_sub(9).max(1),
                        Style::new().fg(theme.semantic.text.primary),
                    );
                    layout.body(q.id, &tr("quest-you"), lines, false);
                }
                Post::Answer { body, streaming } => {
                    let lines = layout.answer(body, *streaming);
                    layout.body(q.id, "Peri", lines, true);
                }
            }
        }
        if !mark.archived {
            layout.reply(&q, state);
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
    }
    layout.rows
}

#[cfg(test)]
#[path = "view_test.rs"]
mod tests;
