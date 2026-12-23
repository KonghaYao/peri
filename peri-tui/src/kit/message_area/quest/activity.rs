//! Pure phase selection for the Quest loading row.
use crate::i18n::{tr, tr_args};
use crate::kit::atoms::ViewModelsSnapshot;
use crate::kit::tool_display::format_tool_name;
use crate::kit::tui_render_unit::TuiRenderUnit;
use peri_theme::theme::ThemeDefinition;
use peri_tui_components::spinner::Spinner;
use peri_tui_components::text::truncate_to_width;
use ratatui_kit::ratatui::style::Style;
use ratatui_kit::ratatui::text::{Line, Span};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Activity {
    Tool(String),
    Answering,
    Thinking,
}

#[derive(Default)]
struct Signals {
    tool: Option<String>,
    answering: bool,
}

impl Signals {
    /// Walk the current turn from its tail. A user bubble is the turn boundary:
    /// stopping there keeps stale running entries from old turns out of the
    /// loading phase. A running tool wins over an in-flight answer, while a
    /// streaming bubble or reasoning only marks the answer.
    fn visit<'a>(&mut self, units: impl DoubleEndedIterator<Item = &'a TuiRenderUnit>) -> bool {
        for unit in units {
            match unit {
                TuiRenderUnit::TuiUserBubble(_) => return false,
                TuiRenderUnit::TuiToolCard(card) if card.is_running => {
                    self.tool = Some(format_tool_name(&card.tool_name));
                    return true;
                }
                TuiRenderUnit::TuiCollapsedGroup(group) => {
                    if self.visit(group.view_models.iter().rev()) {
                        return true;
                    }
                }
                TuiRenderUnit::TuiSubAgentGroup(group) => {
                    if self.visit(group.view_models.iter().rev()) {
                        return true;
                    }
                    if group.is_running {
                        let name = if group.agent_name.is_empty() {
                            "Agent".to_string()
                        } else {
                            format_tool_name(&group.agent_name)
                        };
                        self.tool = Some(name);
                        return true;
                    }
                }
                TuiRenderUnit::TuiAssistantBubble(bubble)
                    if bubble.started_at.is_some()
                        || bubble
                            .reasoning
                            .as_ref()
                            .is_some_and(|block| block.is_running) =>
                {
                    self.answering = true;
                }
                _ => {}
            }
        }
        false
    }
}

pub(super) fn activity(snapshot: &ViewModelsSnapshot) -> Activity {
    let mut signals = Signals::default();
    signals.visit(snapshot.items.iter().rev());
    if let Some(tool) = signals.tool {
        Activity::Tool(tool)
    } else if signals.answering {
        Activity::Answering
    } else {
        Activity::Thinking
    }
}

/// Cached phase selection for the snapshot currently on screen. Heartbeat
/// frames re-render without changing the snapshot; keying by publication
/// generation lets those frames reuse the previous scan instead of walking
/// the trailing turn again.
#[derive(Default)]
pub(super) struct Cache {
    generation: Option<u64>,
    activity: Option<Activity>,
}

impl Cache {
    pub(super) fn activity(&mut self, snapshot: &ViewModelsSnapshot) -> &Activity {
        if self.generation != Some(snapshot.generation) || self.activity.is_none() {
            self.activity = Some(activity(snapshot));
            self.generation = Some(snapshot.generation);
        }
        self.activity.as_ref().expect("activity cache is populated")
    }
}

pub(super) fn loading_line(
    activity: &Activity,
    theme: &ThemeDefinition,
    frame: u64,
    width: u16,
) -> Line<'static> {
    if width == 0 {
        return Line::default();
    }
    let semantic = theme.semantic;
    let label = match activity {
        Activity::Tool(tool) => tr_args(
            "quest-loading-tools",
            &[("tool".to_string(), tool.clone().into())],
        ),
        Activity::Answering => tr("quest-loading-answer"),
        Activity::Thinking => tr("quest-loading-thinking"),
    };
    let leading = width >= 3;
    let chrome = if leading { 3 } else { 2 };
    let label = truncate_to_width(&label, usize::from(width).saturating_sub(chrome));
    let text = if label.is_empty() {
        Line::default()
    } else {
        Line::from(Span::styled(
            label,
            Style::default().fg(semantic.text.muted),
        ))
    };
    let mut line = Spinner::new(crate::components::spinner::animation::BRAILLE_FRAMES, frame)
        .icon_style(Style::default().fg(semantic.accent))
        .text(text)
        .line();
    if leading {
        line.spans.insert(0, Span::raw(" "));
    }
    line
}
