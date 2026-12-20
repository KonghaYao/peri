//! tui-chart gallery for the storybook: one variant per upstream example.
//!
//! Demo data and widget configuration are adapted from tui-chart 0.6.6
//! (`examples/*.rs`), MIT licensed:
//!
//! MIT License
//!
//! Copyright (c) 2025 Sorin Albu-Irimies
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy
//! of this software and associated documentation files (the "Software"), to deal
//! in the Software without restriction, including without limitation the rights
//! to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
//! copies of the Software, and to permit persons to whom the Software is
//! furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in all
//! copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
//! SOFTWARE.
//!
//! Every demo is a deterministic, non-animated frame: no clock and no
//! terminal I/O. Rectangles smaller than [`MIN_WIDTH`] × [`MIN_HEIGHT`] are
//! skipped so the storybook can render at any terminal size.

mod dashboard;
mod simple;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::widgets::{Block, Clear, Paragraph, Widget};

/// Smallest rectangle a demo attempts to draw into.
const MIN_WIDTH: u16 = 12;
const MIN_HEIGHT: u16 = 4;

/// One gallery variant: the upstream example name, a one-line note and the
/// frame renderer.
pub(crate) struct Demo {
    pub(crate) key: &'static str,
    pub(crate) note: &'static str,
    draw: fn(Rect, &mut Buffer),
}

/// Gallery variants in upstream example order.
pub(crate) const DEMOS: &[Demo] = &[
    Demo {
        key: "bars",
        note: "Grouped quarterly bars with value labels.",
        draw: simple::bars,
    },
    Demo {
        key: "boxplot",
        note: "Four sampled groups, mean and outliers shown.",
        draw: simple::boxplot,
    },
    Demo {
        key: "bubble",
        note: "Three markets, bubble size is users.",
        draw: simple::bubble,
    },
    Demo {
        key: "bullet",
        note: "Four KPIs against targets and ranges.",
        draw: simple::bullet,
    },
    Demo {
        key: "calendar",
        note: "Half-year contribution calendar with legend.",
        draw: simple::calendar,
    },
    Demo {
        key: "candlestick",
        note: "200 candles with volume and a SMA20 overlay.",
        draw: simple::candlestick,
    },
    Demo {
        key: "chartstack",
        note: "Three weighted panes sharing one stack.",
        draw: simple::chartstack,
    },
    Demo {
        key: "depth",
        note: "Order-book depth with mid price and spread.",
        draw: simple::depth,
    },
    Demo {
        key: "funnel",
        note: "Conversion funnel with taper and percentages.",
        draw: simple::funnel,
    },
    Demo {
        key: "gantt",
        note: "Project schedule with a today marker.",
        draw: simple::gantt,
    },
    Demo {
        key: "gauge",
        note: "Linear gauge with bands and a target.",
        draw: simple::gauge,
    },
    Demo {
        key: "heatmap",
        note: "7 × 24h · ░ low → █ high",
        draw: simple::heatmap,
    },
    Demo {
        key: "histogram",
        note: "2000 samples, 12 bins, KDE and mean/median.",
        draw: simple::histogram,
    },
    Demo {
        key: "line",
        note: "Three series with bands, annotations and legend.",
        draw: simple::line,
    },
    Demo {
        key: "lollipop",
        note: "Sorted language satisfaction scores.",
        draw: simple::lollipop,
    },
    Demo {
        key: "paired_bars",
        note: "Before/after pairs in the inline layout.",
        draw: simple::paired_bars,
    },
    Demo {
        key: "pie",
        note: "Language share with a legend.",
        draw: simple::pie,
    },
    Demo {
        key: "radar",
        note: "Two filled series over six axes.",
        draw: simple::radar,
    },
    Demo {
        key: "radial",
        note: "Three concentric activity rings.",
        draw: simple::radial,
    },
    Demo {
        key: "renko",
        note: "Renko bricks from a 300-step random walk.",
        draw: simple::renko,
    },
    Demo {
        key: "rose",
        note: "Monthly rainfall as a polar area chart.",
        draw: simple::rose,
    },
    Demo {
        key: "sankey",
        note: "Money flow through budget and savings.",
        draw: simple::sankey,
    },
    Demo {
        key: "slope",
        note: "Popularity change between 2022 and 2025.",
        draw: simple::slope,
    },
    Demo {
        key: "sparkline",
        note: "Bar, area, line and win/loss sparklines.",
        draw: simple::sparkline,
    },
    Demo {
        key: "stacked_area",
        note: "Four services stacked, outline on.",
        draw: simple::stacked_area,
    },
    Demo {
        key: "stream",
        note: "Rolling price with a volume pane.",
        draw: simple::stream,
    },
    Demo {
        key: "treemap",
        note: "Two groups of four languages, values shown.",
        draw: simple::treemap,
    },
    Demo {
        key: "violin",
        note: "Unimodal, bimodal and wide distributions.",
        draw: simple::violin,
    },
    Demo {
        key: "waterfall",
        note: "Quarterly deltas from an initial 100.",
        draw: simple::waterfall,
    },
    Demo {
        key: "instruments",
        note: "Oscilloscope ECG panel (upstream page 1).",
        draw: dashboard::instruments,
    },
    Demo {
        key: "cyber",
        note: "Glow, chamfered frames and instrument panels.",
        draw: dashboard::cyber,
    },
    Demo {
        key: "themes",
        note: "Eight widgets sharing the storybook theme.",
        draw: dashboard::themes,
    },
    Demo {
        key: "showcase",
        note: "Five chart types in one dashboard.",
        draw: dashboard::showcase,
    },
    Demo {
        key: "interactive",
        note: "Line chart with one pinned hover tooltip.",
        draw: dashboard::interactive,
    },
    Demo {
        key: "bench",
        note: "Static frame from the benchmark data sets.",
        draw: dashboard::bench,
    },
];

/// Render demo `demo` into `area`; unknown indices and tiny rectangles are
/// ignored instead of panicking.
pub(crate) fn render_demo(demo: usize, area: Rect, buf: &mut Buffer) {
    let Some(demo) = DEMOS.get(demo) else {
        return;
    };
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        return;
    }
    (demo.draw)(area, buf);
    if !has_plot_content(area, buf) {
        Clear.render(area, buf);
        let style =
            crate::stories::normal_style().bg(crate::stories::theme().semantic.surface.default);
        buf.set_style(area, style);
        let message = if area.width >= 15 {
            "Resize terminal"
        } else {
            "Resize"
        };
        Paragraph::new(message).centered().render(
            Rect::new(area.x, area.y + area.height / 2, area.width, 1),
            buf,
        );
    }
}

// A widget may draw its titled frame before discovering the plot won't fit.
// Count text (e.g. funnel values) as well as marks, but ignore every panel's title.
fn has_plot_content(area: Rect, buf: &Buffer) -> bool {
    for y in area.y..area.bottom() {
        let mut title = false;
        for x in area.x..area.right() {
            match buf[(x, y)].symbol() {
                "┌" | "╭" | "┏" => title = true,
                "┐" | "╮" | "┓" => title = false,
                s if !title && s.chars().any(|c| !matches!(c, ' ' | '⠀' | '─'..='╿')) => {
                    return true;
                }
                _ => {}
            }
        }
    }
    false
}

fn block(title: &'static str) -> Block<'static> {
    Block::bordered().title(title)
}

/// Deterministic xorshift RNG copied from the upstream examples so the demo
/// data matches without an extra dependency.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Approximate standard normal (sum of uniforms).
    fn gauss(&mut self) -> f64 {
        (0..12).map(|_| self.unit()).sum::<f64>() - 6.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_all_render(width: u16, height: u16) {
        for (index, demo) in DEMOS.iter().enumerate() {
            let area = Rect::new(0, 0, width, height);
            let mut buf = Buffer::empty(area);
            render_demo(index, area, &mut buf);
            let drawn = buf
                .content()
                .iter()
                .any(|cell| !cell.symbol().trim().is_empty());
            assert!(
                drawn,
                "demo {index} ({}) rendered nothing at {width}x{height}",
                demo.key
            );
        }
    }

    #[test]
    fn every_demo_renders_at_the_default_size() {
        assert_all_render(100, 32);
    }

    #[test]
    fn every_demo_renders_in_a_small_buffer() {
        assert_all_render(40, 10);
    }

    #[test]
    fn compact_gallery_replaces_empty_panels_but_keeps_data() {
        // The 40 × 10 storybook viewport leaves an 18 × 5 chart area.
        for (key, expected) in [
            ("bars", "Resize terminal"),
            ("chartstack", "Resize terminal"),
            ("showcase", "Resize terminal"),
            ("bench", "Resize terminal"),
            ("heatmap", "Resize terminal"),
            ("gauge", "55%"),
            ("funnel", "Visitors 12k"),
        ] {
            let index = DEMOS
                .iter()
                .position(|demo| demo.key == key)
                .expect("registered gallery demo");
            let mut buf = Buffer::empty(Rect::new(0, 0, 40, 10));
            render_demo(index, Rect::new(21, 3, 18, 5), &mut buf);
            let output: String = buf.content().iter().map(|cell| cell.symbol()).collect();
            assert!(output.contains(expected), "{key}: {output}");
        }
    }

    #[test]
    fn compact_heatmap_keeps_every_hour_and_both_axis_endpoints() {
        // A framed 30 × 12 heatmap has one screen cell per sample.
        let mut reference = Buffer::empty(Rect::new(0, 0, 30, 12));
        simple::heatmap(reference.area, &mut reference);
        for (width, height, plot_height) in [(26, 10, 7), (27, 13, 8), (28, 15, 10)] {
            // 28 × 15 is the chart pane in a 60 × 20 storybook.
            let area = Rect::new(31, 3, width, height);
            let mut buf = Buffer::empty(area);
            simple::heatmap(area, &mut buf);
            for day in 0..7 {
                let y = area.y + 1 + day * plot_height / 7;
                for hour in 0..24 {
                    let actual = &buf[(area.right() - 24 + hour, y)];
                    let expected = &reference[(5 + hour, 1 + day)];
                    assert_eq!(actual.bg, expected.bg, "{width}x{height} day {day} h{hour}");
                    assert_eq!(actual.symbol(), expected.symbol());
                }
            }
            let labels: String = (area.x..area.right())
                .map(|x| buf[(x, area.y + 2 + plot_height)].symbol())
                .collect();
            assert_eq!(
                labels.split_whitespace().collect::<Vec<_>>(),
                ["00", "04", "08", "12", "16", "20", "23"]
            );
        }
    }

    #[test]
    fn heatmap_labels_the_last_hour_at_intermediate_widths() {
        for width in 26..=140 {
            let area = Rect::new(0, 0, width, 15);
            let mut buf = Buffer::empty(area);
            simple::heatmap(area, &mut buf);
            let labels: String = (0..width).map(|x| buf[(x, 12)].symbol()).collect();
            assert!(
                labels.contains("00") && labels.trim_end_matches([' ', '│']).ends_with("23"),
                "{width}: {labels}"
            );
        }
    }

    #[test]
    fn heatmap_keeps_viridis_fill_and_encodes_values_when_colors_are_stripped() {
        let area = Rect::new(0, 0, 30, 12);
        let mut buf = Buffer::empty(area);
        simple::heatmap(area, &mut buf);
        // One cell per hour and day at this size. The peak and trough are
        // Monday at 05:00 and Saturday at 14:00.
        for point in [(10, 1), (19, 6)] {
            assert_eq!(buf[point].fg, buf[point].bg);
        }
        assert_ne!(buf[(10, 1)].bg, buf[(19, 6)].bg);
        peri_tui_components::style::strip_buffer_colors(&mut buf);
        assert_eq!(buf[(10, 1)].symbol(), "█");
        assert_eq!(buf[(19, 6)].symbol(), "░");
        for density in ["░", "▒", "▓", "█"] {
            assert!(buf.content().iter().any(|cell| cell.symbol() == density));
        }
    }

    #[test]
    fn every_demo_key_is_unique() {
        for (index, demo) in DEMOS.iter().enumerate() {
            assert!(!demo.key.is_empty());
            assert!(!demo.note.is_empty());
            assert!(
                DEMOS[index + 1..].iter().all(|other| other.key != demo.key),
                "duplicate demo key {}",
                demo.key
            );
        }
        assert_eq!(DEMOS.len(), 35);
    }

    #[test]
    fn bench_data_is_built_once_and_renders_deterministically() {
        let area = Rect::new(0, 0, 100, 32);
        let mut first = Buffer::empty(area);
        let mut second = Buffer::empty(area);
        dashboard::bench(area, &mut first);
        dashboard::bench(area, &mut second);
        assert_eq!(first.content(), second.content());
        assert!(std::ptr::eq(
            dashboard::bench_charts(),
            dashboard::bench_charts()
        ));
    }

    #[test]
    fn tiny_and_unknown_rectangles_are_ignored() {
        for index in 0..=DEMOS.len() {
            for (width, height) in [
                (0, 0),
                (0, 5),
                (5, 0),
                (1, 1),
                (5, 3),
                (11, 4),
                (12, 3),
                (12, 4),
                (12, 5),
                (15, 5),
            ] {
                let area = Rect::new(0, 0, width, height);
                let mut buf = Buffer::empty(area);
                render_demo(index, area, &mut buf);
            }
        }
    }
}
