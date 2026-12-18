//! 工具折叠组的固定快照。重试只回放一段动画，不启动进程。

use std::time::Instant;

use peri_tui_components::button::{Button, ButtonChrome, ButtonState, ButtonTone};
use peri_tui_components::shimmer::{ShimmerStyle, shimmer_spans};
use peri_tui_components::spinner::Spinner;
use peri_tui_components::text::truncate_to_width;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use super::spinner::{self, SpinnerCase, SpinnerState, TOOL_FRAMES};
use super::{StoryState, Variant, rect_contains, theme};

pub(super) const VARIANTS: &[Variant] = &[
    Variant {
        key: "running",
        note: "Click the group title to fold the running tools.",
        initial: || initial(Phase::Running),
    },
    Variant {
        key: "passed",
        note: "Click the folded group to inspect the completed checks.",
        initial: || initial(Phase::Passed),
    },
    Variant {
        key: "retry",
        note: "Click Retry to replay the check locally. No command runs.",
        initial: || initial(Phase::Failed),
    },
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Running,
    Failed,
    Retrying,
    Passed,
}

pub(crate) struct ActivityState {
    phase: Phase,
    expanded: bool,
    clock: SpinnerState,
    title: Rect,
    retry: Rect,
}

fn initial(phase: Phase) -> StoryState {
    StoryState::Activity(ActivityState {
        phase,
        expanded: phase != Phase::Passed,
        clock: SpinnerState::new(SpinnerCase::Tool),
        title: Rect::default(),
        retry: Rect::default(),
    })
}

pub(super) fn is_animating(state: &ActivityState) -> bool {
    matches!(state.phase, Phase::Running | Phase::Retrying)
}

pub(super) fn tick_at(state: &mut ActivityState, now: Instant) {
    if is_animating(state) {
        spinner::tick_at(&mut state.clock, now);
        if state.phase == Phase::Retrying && state.clock.frame >= 20 {
            state.phase = Phase::Passed;
        }
    }
}

pub(super) fn mouse(state: &mut ActivityState, mouse: &MouseEvent, area: Rect) -> bool {
    let hit = |rect| rect_contains(rect, mouse.column, mouse.row);
    if mouse.kind != MouseEventKind::Down(MouseButton::Left) || !hit(area) {
        return false;
    }
    if hit(state.title) {
        state.expanded = !state.expanded;
        state.retry = Rect::default();
        return true;
    }
    if state.phase == Phase::Failed && hit(state.retry) {
        state.phase = Phase::Retrying;
        state.clock = SpinnerState::new(SpinnerCase::Tool);
        state.clock.frame = 0;
        return true;
    }
    false
}

fn heading(state: &ActivityState, width: usize) -> Line<'static> {
    let sem = theme().semantic;
    let failed = match state.phase {
        Phase::Failed if width < 14 => " ×1",
        Phase::Failed => " · 1 failed",
        _ => "",
    };
    let title = truncate_to_width(
        "Read · Edit · Shell",
        width.saturating_sub(2 + failed.width()),
    );
    let mut spans = vec![Span::styled(
        if state.expanded { "▾ " } else { "▸ " },
        Style::new().fg(sem.text.dim),
    )];
    // 与消息区一致，扫光只改变字重，失败计数不参与动画。
    let shimmer = ShimmerStyle {
        base: sem.text.muted,
        highlight: sem.text.muted,
        truecolor: false,
        animated: is_animating(state),
    };
    for mut span in shimmer_spans(&title, state.clock.frame.saturating_mul(100), shimmer) {
        span.style = span.style.remove_modifier(Modifier::DIM);
        spans.push(span);
    }
    spans.push(Span::styled(failed, Style::new().fg(sem.status.error)));
    Line::from(spans)
}

fn tools(state: &ActivityState, width: usize) -> ([Line<'static>; 3], &'static str) {
    let sem = theme().semantic;
    let muted = Style::new().fg(sem.text.muted);
    let (icon, color, result) = match state.phase {
        Phase::Running | Phase::Retrying => (
            Spinner::new(TOOL_FRAMES, state.clock.frame)
                .glyph()
                .unwrap_or('*'),
            sem.status.running,
            if state.phase == Phase::Retrying {
                "Retrying…"
            } else {
                "Running tests…"
            },
        ),
        Phase::Passed => ('✓', sem.status.success, "12 passed · 0 failed"),
        Phase::Failed => (
            '×',
            sem.status.error,
            "Timed out waiting for the build lock",
        ),
    };
    let lines = [
        ('✓', sem.status.success, "Read", "tests/wrap.rs"),
        ('✓', sem.status.success, "Edit", "src/text.rs"),
        (icon, color, "Shell", "cargo test"),
    ]
    .map(|(symbol, tone, name, summary)| {
        let error = if symbol == '×' { " — Failed" } else { "" };
        let budget = width.saturating_sub(3 + name.width() + error.width());
        let detail = if budget == 0 {
            String::new()
        } else {
            format!(" {}", truncate_to_width(summary, budget))
        };
        Line::from(vec![
            Span::styled(format!("{symbol} "), Style::new().fg(tone)),
            Span::styled(name, muted.add_modifier(Modifier::BOLD)),
            Span::styled(detail, muted),
            Span::styled(error, Style::new().fg(sem.status.error)),
        ])
    });
    (lines, result)
}

pub(super) fn render(state: &mut ActivityState, area: Rect, buf: &mut Buffer) {
    state.title = Rect::default();
    state.retry = Rect::default();
    let area = area.intersection(buf.area);
    if area.is_empty() {
        return;
    }
    let sem = theme().semantic;
    let muted = Style::new().fg(sem.text.muted);
    let rail = Style::new().fg(sem.text.secondary);
    let mut rows = area.rows();
    let stepped = area.width >= 60 && area.height >= 11;
    if stepped {
        Line::from(vec![
            Span::styled(" │  ", rail),
            Span::raw("Fix wide-character wrapping and run the tests."),
        ])
        .render(rows.next().unwrap(), buf);
        Span::styled(" ╰─╮", rail).render(rows.next().unwrap(), buf);
    }
    let inset = |row: Rect| {
        let pad = if stepped { 3 } else { 1 };
        Rect::new(
            row.x.saturating_add(pad),
            row.y,
            row.width.saturating_sub(pad),
            1,
        )
    };
    let title = inset(rows.next().unwrap());
    state.title = title;
    heading(state, usize::from(title.width)).render(title, buf);
    if state.expanded {
        let (lines, result) = tools(state, usize::from(title.width));
        for line in lines {
            let Some(row) = rows.next() else { return };
            line.render(inset(row), buf);
        }
        // 短视口优先留下重试按钮和结果，再放完整命令。
        let reserve = usize::from(state.phase == Phase::Failed);
        let available = rows.size_hint().0.saturating_sub(reserve);
        let details = [
            ("$ cargo test --test wrap", sem.syntax.command),
            (result, sem.text.secondary),
        ];
        for (text, tone) in details
            .into_iter()
            .skip(details.len().saturating_sub(available))
        {
            let row = inset(rows.next().unwrap());
            Line::from(vec![
                Span::styled("│ ", muted),
                Span::styled(
                    truncate_to_width(text, usize::from(row.width.saturating_sub(2))),
                    Style::new().fg(tone),
                ),
            ])
            .render(row, buf);
        }
        if state.phase == Phase::Failed
            && let Some(row) = rows.next()
        {
            let button = Button::new(
                "Retry",
                ButtonChrome::Filled,
                ButtonTone::Primary,
                ButtonState::Normal,
            );
            let mut target = inset(row);
            target.width = target.width.min(button.width());
            state.retry = target;
            button.render(buf, target, theme());
        }
    }
    if state.phase == Phase::Passed {
        if stepped && let Some(row) = rows.next() {
            Span::styled(" ╭─╯", Style::new().fg(sem.accent)).render(row, buf);
        }
        if let Some(row) = rows.next() {
            Line::from(vec![
                Span::styled(" │  ", Style::new().fg(sem.accent)),
                Span::raw(if stepped {
                    "All 12 checks passed, including 你好 and emoji."
                } else {
                    "12 passed"
                }),
            ])
            .render(row, buf);
        }
    }
}

#[cfg(test)]
#[path = "activity_test.rs"]
mod tests;
