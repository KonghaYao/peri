//! Local deployment plan inspired by vercel-labs/tui's deploy.ts @ 908ff8e.
//! All derived output comes from the live controls; nothing is sent.

use peri_tui_components::choice::{ChoiceKind, Listbox, Select};
use peri_tui_components::form::FormStyles;
use peri_tui_components::list_nav::{cycle_next, cycle_previous};
use peri_tui_components::slider::Slider;
use peri_tui_components::switch::Switch;
use peri_tui_components::text::truncate_to_width;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;

use super::{StoryState, Variant, theme};

pub(crate) const VARIANTS: &[Variant] = &[
    Variant {
        key: "deploy",
        note: "Choose targets and drag traffic to update the local plan.",
        initial: || StoryState::Controls(Box::new(Preview::new(false))),
    },
    Variant {
        key: "select-open",
        note: "Pick a region. Esc or click outside to cancel.",
        initial: || StoryState::Controls(Box::new(Preview::new(true))),
    },
];

const PROJECTS: &[&str] = &["tui-web", "tui-api", "tui-docs"];
const TARGETS: &[&str] = &["Production", "Preview", "Development"];
const STRATEGIES: &[&str] = &["Canary", "Rolling", "Blue-green"];
const REGIONS: &[&str] = &[
    "iad1   Washington",
    "fra1   Frankfurt",
    "hnd1   Tokyo",
    "sin1   Singapore",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Project,
    Targets,
    Strategy,
    Region,
    Traffic,
    Rollback,
}

const FIELDS: [Field; 6] = [
    Field::Project,
    Field::Targets,
    Field::Strategy,
    Field::Region,
    Field::Traffic,
    Field::Rollback,
];

pub(crate) struct Preview {
    project: Listbox,
    targets: Listbox,
    strategy: Listbox,
    region: Select,
    traffic: Slider,
    rollback: Switch,
    focus: Field,
    compact_header: Option<Rect>,
}

impl Preview {
    fn new(open: bool) -> Self {
        let mut region = Select::new(Some(0));
        if open {
            region.open();
        }
        Self {
            project: Listbox::automatic(0),
            targets: Listbox::new(ChoiceKind::CheckboxGroup, [0, 1]),
            strategy: Listbox::new(ChoiceKind::RadioGroup, [0]),
            region,
            traffic: Slider::new(0.0, 100.0, 5.0, 35.0),
            rollback: Switch::new(true),
            compact_header: None,
            focus: if open { Field::Region } else { Field::Targets },
        }
    }

    pub(crate) fn modal(&self) -> bool {
        self.region.is_open()
    }

    pub(crate) fn cancel_drag(&mut self) {
        self.traffic.cancel_drag();
    }

    pub(crate) fn key(&mut self, key: KeyEvent) -> bool {
        if self.modal() {
            return self.region.key(REGIONS, key);
        }
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            self.cycle(key.code == KeyCode::Tab);
            return true;
        }
        match self.focus {
            Field::Project => self.project.key(PROJECTS, key),
            Field::Targets => self.targets.key(TARGETS, key),
            Field::Strategy => self.strategy.key(STRATEGIES, key),
            Field::Region => self.region.key(REGIONS, key),
            Field::Traffic => self.traffic.key(key),
            Field::Rollback => self.rollback.key(key),
        }
    }

    fn cycle(&mut self, forward: bool) {
        self.cancel_drag();
        let index = FIELDS
            .iter()
            .position(|&f| f == self.focus)
            .unwrap_or_default();
        self.focus = FIELDS[if forward {
            cycle_next(index, FIELDS.len())
        } else {
            cycle_previous(index, FIELDS.len())
        }];
    }

    pub(crate) fn mouse(&mut self, event: MouseEvent) -> bool {
        if self.modal() {
            return self.region.mouse(REGIONS, event);
        }
        if let Some(header) = self.compact_header
            && event.kind == MouseEventKind::Down(MouseButton::Left)
            && header.contains((event.column, event.row).into())
        {
            self.cycle(event.column >= header.x + header.width / 2);
            return true;
        }
        for field in FIELDS {
            if self.compact_header.is_some() && self.focus != field {
                continue;
            }
            let handled = match field {
                Field::Project => self.project.mouse(PROJECTS, event),
                Field::Targets => self.targets.mouse(TARGETS, event),
                Field::Strategy => self.strategy.mouse(STRATEGIES, event),
                Field::Region => self.region.mouse(REGIONS, event),
                Field::Traffic => self.traffic.mouse(event),
                Field::Rollback => self.rollback.mouse(event),
            };
            if handled {
                if field != Field::Traffic {
                    self.cancel_drag();
                }
                self.focus = field;
                return true;
            }
        }
        false
    }

    fn draw_traffic(&mut self, row: Rect, buf: &mut Buffer) {
        let track = Rect {
            width: row.width.saturating_sub(5),
            ..row
        };
        self.traffic
            .render(track, buf, theme(), self.focus == Field::Traffic);
        Line::styled(
            format!("{:.0}%", self.traffic.value()),
            super::accent_style(),
        )
        .right_aligned()
        .render(row, buf);
    }

    // Short previews show one complete field. Click either half of the
    // header to cycle fields without depending on keyboard focus.
    fn compact(&mut self, area: Rect, buf: &mut Buffer) {
        let header = area.rows().next().unwrap_or_default();
        self.compact_header = Some(header);
        let body = Rect::new(
            area.x,
            header.bottom(),
            area.width,
            area.height.saturating_sub(1),
        );
        let name = match self.focus {
            Field::Project => "Project",
            Field::Targets => "Environments",
            Field::Strategy => "Strategy",
            Field::Region => "Region",
            Field::Traffic => "Traffic",
            Field::Rollback => "Recovery",
        };
        let name = truncate_to_width(name, usize::from(header.width.saturating_sub(4)));
        Line::styled(format!("‹ {name} ›"), super::accent_style())
            .centered()
            .render(header, buf);
        match self.focus {
            Field::Project => self.project.render(PROJECTS, body, buf, theme(), true),
            Field::Targets => self.targets.render(TARGETS, body, buf, theme(), true),
            Field::Strategy => self.strategy.render(STRATEGIES, body, buf, theme(), true),
            Field::Region => self.region.render(REGIONS, body, buf, theme(), true),
            Field::Traffic => self.draw_traffic(body.rows().next().unwrap_or_default(), buf),
            Field::Rollback => self
                .rollback
                .render("Auto rollback", body, buf, theme(), true),
        }
    }

    pub(crate) fn render(&mut self, area: Rect, buf: &mut Buffer) {
        let wide = area.width >= 44;
        let minimum = if wide { 10 } else { 19 };
        if area.height < minimum {
            self.compact(area, buf);
            return;
        }
        self.compact_header = None;
        let styles = FormStyles::from_theme(theme());
        let pad = u16::from(area.width >= 62);
        let width = area.width.saturating_sub(pad * 2).min(88);
        let x = area.x + (area.width - width) / 2;
        let roomy = area.height >= 20 && wide;
        let header = if roomy { 1 } else { 0 };
        let line = |dy: u16| Rect::new(x, area.y.saturating_add(dy), width, 1).intersection(area);
        let rule = || Line::styled("─".repeat(usize::from(width)), styles.border);
        let label = |name, field| {
            Line::styled(
                name,
                if self.focus == field {
                    styles.accent.add_modifier(Modifier::BOLD)
                } else {
                    styles.muted
                },
            )
        };
        Line::from(vec![
            Span::styled("▲  ", styles.accent),
            Span::styled("Deployment plan", styles.title),
            Span::styled("   /   dry run", styles.muted),
        ])
        .render(line(header), buf);
        rule().render(line(header + 1), buf);

        let start = header + 2 + u16::from(roomy);
        let groups = [
            ("Project", Field::Project, &mut self.project, PROJECTS),
            ("Environments", Field::Targets, &mut self.targets, TARGETS),
            ("Strategy", Field::Strategy, &mut self.strategy, STRATEGIES),
        ];
        for (i, (name, field, list, items)) in groups.into_iter().enumerate() {
            let i = i as u16;
            let (left, top, size) = if wide {
                (x + i * (width / 3), start, (width / 3).saturating_sub(1))
            } else {
                (x, start + i * 4, width)
            };
            let title = Rect::new(left, area.y.saturating_add(top), size, 1);
            label(name, field).render(title.intersection(area), buf);
            let visible_width = if field == Field::Project {
                size.min(15)
            } else {
                size
            };
            let rows =
                Rect::new(left, title.y.saturating_add(1), visible_width, 3).intersection(area);
            list.render(items, rows, buf, theme(), self.focus == field);
        }

        let region_y = start + if wide { 5 } else { 12 };
        let gap = if roomy { 2 } else { 1 };
        let offset = (width / 3).clamp(9, 14);
        let region = line(region_y);
        let traffic = line(region_y + gap);
        let rollback = line(region_y + 2 * gap);
        for (name, field, row) in [
            ("Region", Field::Region, region),
            ("Traffic", Field::Traffic, traffic),
            ("Recovery", Field::Rollback, rollback),
        ] {
            label(name, field).render(
                Rect {
                    width: row.width.min(offset),
                    ..row
                },
                buf,
            );
        }
        let trail = |row: Rect| Rect {
            x: row.x.saturating_add(offset),
            width: row.width.saturating_sub(offset),
            ..row
        };
        self.draw_traffic(trail(traffic), buf);
        self.rollback.render(
            if trail(rollback).width >= 17 {
                "Auto rollback"
            } else {
                "Auto"
            },
            trail(rollback),
            buf,
            theme(),
            self.focus == Field::Rollback,
        );

        let summary = region_y + gap * 2 + 1 + u16::from(roomy);
        rule().render(line(summary), buf);
        if self.targets.selected().is_none() {
            Line::styled("Choose at least one environment.", styles.warning)
                .render(line(summary + 1), buf);
        } else {
            let region_code = REGIONS[self.region.selected().unwrap_or_default()]
                .split_whitespace()
                .next()
                .unwrap_or_default();
            let strategy = STRATEGIES[self.strategy.highlighted()];
            let project = PROJECTS[self.project.highlighted()];
            Line::from(vec![
                Span::styled("✓ Ready", styles.success),
                Span::styled(
                    format!("   {project}  ·  {strategy}  ·  {region_code}"),
                    styles.text,
                ),
            ])
            .render(line(summary + 1), buf);
            for (i, target) in self.targets.selections().enumerate() {
                let name = TARGETS[target];
                Line::from(vec![
                    Span::styled(format!("  {name:<14}"), styles.muted),
                    Span::styled(
                        format!("{project}-{}.example", name.to_lowercase()),
                        styles.text,
                    ),
                ])
                .render(line(summary + 2 + i as u16), buf);
            }
        }
        let field = trail(region);
        let menu = Rect::new(field.x, field.y, field.width.min(28), 5).intersection(area);
        self.region
            .render(REGIONS, menu, buf, theme(), self.focus == Field::Region);
    }
}

#[cfg(test)]
#[path = "controls_test.rs"]
mod tests;
