# Terminal components

`peri-tui -> peri-tui-components -> ratatui / ratatui-kit / peri-genui / peri-theme`.

This crate owns rendering and local interaction state only. It does not import
Peri Agent, Session, MCP, configuration, persistence, or application atoms. It
also owns the business-independent renderers moved down from the app: Markdown
(`markdown::*`), OpenUI fence rendering (`genui::*`), width-safe text wrapping
and strictly budgeted truncation (`text::wrap_by_width` /
`text::truncate_to_width`), bounded unified diff parsing (`diff::*`), the input
history cursor state machine (`history::HistoryCursor`), display-column
selection slices (`selection::*`), `NO_COLOR` style stripping (`style::*`),
terminal text safety (`markdown::safety`) and pure value image sampling
(`image::*`: size validation, aspect fitting and half-block lines).

| Primitive | Caller supplies | Component owns |
| --- | --- | --- |
| `input::TextField` | plain-text draft, focus, optional label, width | single-line edits, selection, clipping and click-to-caret mapping. Use `display(width, true)` to mask secrets |
| `choice::ChoiceKind::prefix`, `choice::segment`, `switch::Switch::segments` | localized options, state, theme | choice markers and segmented controls for wrapped rows or inline settings |
| `dialog::Dialog::for_frame` | measured popup bounds and events | modal mouse routing and optional confirmation decisions, without owning application actions |
| `table::Grid` | kit columns and row renderer, theme, fixed panel rows and scroll offset | bordered single-line table, content height, data row hits and reveal in a host ScrollView |
| `scroll_area::reveal_row` | host ScrollView state, target row, content and viewport heights | minimum vertical movement to reveal a row |
| `form::FormStyles` | theme, display-safe values, character offsets, available columns | field focus, caret window, hints and buttons for login and setup |
| `activity::{ActivityRow, ActivitySummary, group_heading}` | semantic tokens, status, labels, width, animation phase | background and scheduled task rows, tool summaries and group headings |
| `list::ListRowStyles`, `tabs::TabStyles` | theme, selected flag | fixed-width markers, label and detail styles, filled rows and active tabs |
| `textarea::TextAreaStyles::from_theme` | theme | cursor, selection and placeholder shared by the composer, forms and question editor |
| `scrollbar::ScrollbarStyles::from_theme` | theme | thumb and arrow styles for both axes |
| `textarea::TextArea` | text state, cursor/selection/placeholder styles, focus | rendering and wrapping |
| `textarea::TextAreaState` | editing commands | text, undo history, cursor and selection |
| `list::ListViewport` | measured content rows, row metrics, item count, selection | visible range and matching hit layout |
| `completion::CompletionPopup::themed` | theme, label/detail rows, selected index, title and empty text | selected marker, visible window (`ListViewport::window`) and the matching `hit_layout()`; `hit()` returns the full-list index |
| `list_nav` | key events and selection | navigation intent and bounds |
| `pagination` | area, page state (`page`, `page_count`, `has_more`), previous/next labels, theme | one-row control layout (previous, page numbers with ellipsis gaps, next) with a label-exact rect per control and a compact fallback on narrow rows |
| `overlay::OverlayFrame::{themed, warning}` | theme, title line, area | top/bottom borders, centred title, `inner()` region and `hit()` (inside/border/outside); never clears |
| `spinner::Spinner` | frame set, external frame index, icon style, pre-formatted text line | frame selection (`frame % len`) and `icon + space + text` composition |
| `shimmer::shimmer_spans` | text, external phase in milliseconds, base/highlight colors, truecolor and reduced-motion flags | per-character cosine band styling (`2s` sweep); no clock, terminal caps or theme atoms |
| `panel_mouse` | last drawn rectangle, row metrics, mouse event | hit testing and local area tracking |
| `panel_layout` | terminal height, theme min/max panel height | transcript reserve, border rows and first-frame content height |
| `scrollbar::VerticalBar` | bar height, viewport rows, content rows, raw offset, thumb/arrow styles | thumb geometry shared by painting and hit testing; `press`/`drag_offset` map both movable-track ends to `0`/`max_offset` |
| `scrollbar::{SCROLL_LINES, bounded_offset, Throttle}` | delta, max offset, caller clock and interval | three-row wheel step, bounded offset arithmetic and caller-time throttling |
| `selection` | line, plain text, visual endpoints | display-column→byte conversion, grapheme-safe slices, Paragraph-based wrap row starts and per-line byte ranges |
| `markdown::parse_markdown*` | source text, width, palette, base foreground | typed segments (text/table/image/genui/mermaid), chunk cache |
| `markdown::table_data_to_lines` | table data, table theme, width | unicode grid layout |
| `markdown::safety` | untrusted display fields | control-character filtering and URL classification |
| `genui::render` | parsed OpenUI segment, width, theme, optional `EvalContext` | layout, styling and button hit ranges |
| `text::wrap_by_width` | text and width | grapheme/display-width wrapping without content loss |
| `text::{truncate_to_width, truncate_to_width_with}` | text and total column budget | ellipsis-inclusive truncation (single `…` or shrinking ASCII dots), grapheme-safe |
| `text::{prefix_by_width, suffix_by_width}` | text and column budget | grapheme-safe slices without decoration |
| `style::{strip_line_colors, strip_style_color}` | styled line or style | color removal only; modifiers, symbols, text and alignment stay |
| `diff::parse_unified_diff` | diff text, path hint, `DiffBudget` | bounded hunks/lines/change counts, line numbers, ranges, truncation counts; `None` for binary or over-budget input |
| `diff::parse_edit_write_summary` | summary text, path hint | `+N`/`−M` block without hunks for Edit/Write summaries |
| `history::HistoryCursor` | one `VecDeque<String>`, current editor text | up/down/exit/reset transitions; draft kept as `Option<String>` (`Some("")` is explicit empty input) |
| `image::ImageData` | width, height, RGBA bytes | buffer-length validation; only valid images reach sampling |
| `image::fit` | image pixels, cell pixels, cell bounds | aspect-preserving cell/pixel target within bounds; half blocks use `(1, 2)` cell pixels |
| `image::halfblock_lines` | valid image, cell area, base style | upper/lower half-block glyphs, alpha-thresholded foreground/background colors and exact column width |
| `image::attachment_label` | 1-based attachment number | stable `[Image #n]` composer label |
| `mermaid` | confirmed source, closed flag, width, job results | statement confirmation, layout, overview and preview state |

The application resolves theme tokens, chooses first-frame panel height, routes
focus, translates business objects to rows and executes actions. A list index is
not a stable business identity; resolve the selected item in the application.
OpenUI interaction state stays in the app: the app passes the evaluation context
to `genui::render` and validates the session epoch separately when it dispatches
an action. No business background tasks or subscriptions are
added here. Local state is dropped with its owner. The application still owns
transcript retention.

Run `./scripts/cargo-rmcp-patched.sh run --locked -p peri-tui-components --example textarea` for deterministic buffer
output at four sizes, focused/unfocused states and empty/CJK/wrapped input.
`./scripts/cargo-rmcp-patched.sh test --locked -p peri-tui-components` exercises editing, selection, undo, navigation,
resize and hit-layout agreement. Full terminal E2E remains in `KonghaYao/peri-e2e`.

### Interactive examples

These Rust examples adapt the [components and examples in vercel-labs/tui](https://github.com/vercel-labs/tui/tree/908ff8e08622523a56d7da4afe9beafde61723d7)
(Copyright 2026 Vercel, Inc., [Apache-2.0](../LICENSE)). They reuse Peri's
theme, layout, drawing and event loop. Fixed fixtures replace the upstream
autoplay script. No example deploys code or writes a profile.

| Start with `./dev-tui.sh --story` | Variants | Component mapping |
| --- | --- | --- |
| `components` | `projects`, `preview`, `dialog`, `empty` | Listbox → `choice::Listbox`, Tabs → `tabs::tab_layout` and `TabStyles`, Input → `input::TextField`, Table → `table::Table`, Dialog → `dialog::Dialog` |
| `controls` | `deploy`, `select-open` | CheckboxGroup and RadioGroup → `choice::ChoiceKind` modes of Listbox, Select → `choice::Select`, Slider → `slider::Slider`, Switch → `switch::Switch` |
| `explorer` | `disk`, `source`, `tail` | Tree → `tree::Tree`, ScrollArea → `scroll_area::ScrollArea` |
| `profile` | `edit`, `required`, `saved` | Form → `form::Form`, Textarea → `textarea::TextArea`, Button → `button::Button`, alongside Input |

Run `./dev-tui.sh --story components --variant preview` and click a build.
Press Esc or click outside the dialog to dismiss it. Use `/` to filter.
In the other examples, drag the traffic slider, click a folder to fold it,
or submit a blank name to see validation. In `tail`, scroll up, click
`[+ append]` and press End to follow new events again. The explorer embeds
a sample of crate sources at build time.

A CLI launch or a click enters the preview. From keyboard navigation, press
Enter to interact. Tab cycles local controls. Esc first dismisses a popup
or clears the active filter, then returns to the sidebar. Ctrl-C always quits.
Add `--theme light` for a light terminal or `--dump --width 112 --height 28`
for a deterministic text snapshot.

The host supplies the theme and routes events against the last painted frame.
Route an open dialog or select before the background, including outside clicks.
Reset index-based controls after a reorder. Tree items need unique values.
`ScrollArea::render_rows` requests only visible rows. For drag selection use
`render_lines` and copy the result of `selected_text` in the host.
Plain form fields are meant for displayable values. Supply validation messages,
handle `FormEvent::Submit` and keep credentials in the masked input flow.

Use `table::Table` for a self-contained, fixed-header table. For a bordered
table in a panel that already owns scrolling, use `table::Grid`. Its column
headings scroll with the rows. Pass the same `Grid::body` to `Grid::item_at`
and `Grid::reveal`, including any visible feedback in the fixed footer.
The host resolves a row to its stable identity before acting on it.

### Checking theme changes

Use `./dev-tui.sh --theme light --story list` or
`./dev-tui.sh --theme dark --story activity` for an interactive preview.
The default is dark. Set `NO_COLOR=1` to check the cursor, row markers and
scrollbar without color. Text dumps omit color information.

Pass the host's current theme to each component. Keep explicit style overrides
for content such as syntax highlighting. Components never subscribe to atoms.
For a text field, mask secrets before passing the displayed string to
`FormStyles::editable_value`. The cursor is a character offset into that
string and the width budget is in terminal cells.

Run `./dev-tui.sh` from the repository root to use the mouse controls.

- click `[expand]` in the top bar to give the preview the full terminal width.
  Click `[split]` to restore the sidebar. The current draft, selected variant and
  fold state stay in place. The shell strips colours when `NO_COLOR` is set
  or `TERM=dumb`.
- the draft editor sits beneath a sample conversation when there is room.
  Only the editor accepts text. Enter inserts a newline locally;
- `form` previews focus on a provider profile, a masked value and a narrow URL.
  Click a field to focus it. Each field uses a preset caret position. The preview
  never reads or changes a profile.
- `activity` shows a running tool group, a completed check and a failed check.
  Click the group title to fold or expand. Retry replays a two-second animation
  without running a shell command;
- `review` parses unified diffs with the default preview budget. Click the file
  header to fold, scroll a short preview or expand for line numbers at 60
  preview columns. Counts include changes outside the visible hunk;
- clicking a story or variant row switches views in one click, matching the
  panel "click as enter" rule;
- clicking inside a `TextArea` focuses it and places the caret with the app's
  rule — visual row from `wrap_text` plus display column — so wide characters
  map by cell width and clicks past the last visual row are ignored;
- clicking a list row selects that item; header/footer rows are inert and the
  scrollbar column is excluded (`panel_mouse::is_scrollbar_column`);
- the completion story paints the same inline popup used by the host's `@` and `/`
  input completion: 2-row window borders, eight content rows, and a selection that
  stays inside `ListViewport`'s window. Clicking a row selects the full-list index
  the same window painted; the empty variant has no clickable row. The wheel moves
  the selection by three rows, and the popup's own height/rows are printed below
  the frame;
- the wheel scrolls lists by three rows per notch — the host's `SCROLL_LINES` — and
  drives the scrollbar story, without moving the list selection. The scrollbar
  story presses and drags the thumb through the same `VerticalBar` geometry it
  paints, so grabbing the thumb middle does not jump and the last movable cell
  reaches the real bottom;
- the Markdown and OpenUI stories feed real source through `parse_markdown` →
  typed segments → `table_data_to_lines` / `genui::render`; the wheel scrolls the
  document by the same three rows and clamps at the rendered content height.
- the overlay story centres a fixed-size popup over the transcript: the preview clears
  the popup once, `OverlayFrame` paints the borders and title, and the footer buttons
  confirm or go back. Body and border clicks are inert. Outside clicks return
  to the host. The wheel scrolls the
  transcript only outside the frame (the HITL popup rule); the download variant shows
  the same shell without a confirm action;
- the spinner story feeds fixed frames: idle holds frame 0, while active and tool
  advance the host-owned index on click; the tool variant previews the glyph the host
  composes into a card header, and the shimmer variant feeds the same 100ms index
  into `shimmer_spans` for the collapsed group title row, so dumps stay
  reproducible;
- the image story generates a RGBA gradient in memory and renders it through
  `image::halfblock_lines`; transparent corners stay blank and every row keeps the
  exact preview column budget, with no file or terminal-protocol access;
- Mermaid character art never wraps: a frame keeps its natural rendered width, so
  a diagram wider than the preview gets a bottom `◄ … ►` bar. Horizontal wheel
  notches move eight columns, and Shift+wheel does the same on a vertical notch;
  the thumb can be grabbed and dragged, and clicking the track jumps to that
  position. Markdown prose still wraps at the column width, so only unwrapped
  diagrams show the bar.

The gallery covers `textarea`, `list`, `scrollbar`, `completion` (`@` rows,
`/` label+description columns, a scrolled window and the empty state),
`activity` (running, passed, retry), `review` (edit, new-file, multi-hunk),
`markdown` (rich text, headings, lists, code, table, image, gen-ui fence,
streaming), `openui` (stack column/row, card, text, heading, list, table, key-value, progress, divider,
button, bar chart, sparkline, streaming, release, checks, native-table, timeline,
heatmap, trends, environments and details), `overlay` (confirm and download),
`spinner` (idle, active, tool and shimmer frames), `image` (half-block RGBA gradient),
`mermaid` (all 33 limu diagram types at fixed 80/40 columns) and `charts`
— one static frame per
`tui-chart` 0.6.6 example (MIT,
Copyright (c) 2025 Sorin Albu-Irimies), themed with the storybook palette. The
`rich-text` variant is the kitchen-sink document: headings,
paragraphs with soft/hard breaks, all inline styles, inline/reference/autolinks,
escapes and entities, inline HTML stripping, nested quotes and lists, five code
block languages plus fallbacks, aligned tables, rules, images and an OpenUI fence.
The `streaming` variants hold a fixed mid-stream cursor, so dumps stay
deterministic. Playback only starts on demand: the last row of the preview is a
draggable progress bar — click or drag to seek — prefixed by an `[ auto ]` button that
plays from the current cursor to 100% in three seconds; at 100% it first rewinds to 0
and replays the whole document. Dragging the bar during playback cancels it immediately.
Markdown shows complete blocks followed by a growing code block, and the OpenUI
fence renders completed items while waiting for the next data boundary. Both
chat and Storybook defer incomplete-expression diagnostics. Try
`./dev-tui.sh --story openui --variant native-table` for exact Markdown lookups.
Use `--variant timeline` for overlapping jobs, `heatmap` for retry hotspots,
`trends` for two series at one scale and `environments` for responsive cards.
The `release` example uses `Changes` with a visible warning. The `checks`
and `details` examples preview controls. Test their local state and editable
drafts in a chat session. The chart gallery is a separate collection of 35
demos. To inspect its monochrome fallback, run
`NO_COLOR=1 ./dev-tui.sh --story charts --variant heatmap`. The Storybook
prompts for a larger viewport if a chart would only render its frame.

The `mermaid` story loads its `.mmd` fixtures at compile time and displays all 33
diagram types at 80 and 40 columns. It shares the inline limu renderer with the
host. For large flowcharts, the renderer builds an overview from the parsed graph
before committing to full layout.
Try the interactive failure case or inspect a deterministic code review.

```sh
./dev-tui.sh --story activity --variant retry
./dev-tui.sh --story review --variant edit --dump --width 100 --height 25
./dev-tui.sh --story mermaid --variant gitGraph
```

Dumps accept `--width`/`--height` (default `100x32`) so wide documents and narrow
layouts can be inspected without a TTY.

Navigation works with the mouse and keyboard. The wheel over the Stories panel
scrolls the story/variant list when the panel cannot show every entry; an
overflowing panel always shows a vertical scrollbar with `▲`/`▼` ends, so the
full chart gallery stays reachable at the default `100x32` and at the `40x10`
minimum. `Up`/`Down` move the selected story or variant, `PageUp`/`PageDown`
move by one viewport, and `Tab` switches focus between the stories and variants
sections. `q`, `Esc` or `Ctrl-C` quit, and while a `TextArea` variant is focused
keys edit its text instead of leaving the storybook (only `Esc`/`Ctrl-C` still
quit there; `Up`/`Down` move the editor caret). Without a TTY, use
`./dev-tui.sh --list` for story keys and
`./dev-tui.sh --dump` (optionally `--story <key> --variant <key>`) or
`./dev-tui.sh --dump-all` for deterministic `TestBackend` snapshots. The registry is in
`src/bin/storybook/stories/catalog.rs`, with the fixtures next to it and the chart
gallery in `src/bin/storybook/charts/`; each story is a
`Story` of static `Variant` initial states and render functions, so adding a case
means appending a variant, not changing the widget under test. Hit testing is
covered by `src/bin/storybook/app_test.rs`, its suites in `app_test/`, and individual story tests.

## Text input composition

`TextArea` renders into a buffer. Its `base_style` and `width_reserve` builders
allow an application to customize the existing fallback/padding style and wrapping
width without changing the origin. Defaults remain black background and two
reserved columns; `show_cursor` is explicitly supplied from application focus.
When the cursor is visible, at least one column is reserved for its trailing cell;
`width_reserve(0)` uses the full width only when the cursor is hidden. A viewport
only one cell wide can still clip a character or its trailing cursor.
The component has no loading state: application status controls borders/labels.

For composition with surrounding lines, call the same renderer with named props:

```rust
use peri_tui_components::textarea::{
    render_multiline_with_cursor, TextAreaRenderOptions, TextAreaStyles,
};
use ratatui::style::Style;

let lines = render_multiline_with_cursor(TextAreaRenderOptions {
    text: "hello 世界",
    cursor: 5,
    selection_range: None,
    placeholder: None,
    styles: TextAreaStyles {
        cursor: Style::default(),
        selection: Style::default(),
        placeholder: Style::default(),
        base: Style::default(),
    },
    max_width: 40,
    viewport_height: 3,
    show_cursor: true,
});
```

`styles.base` retains the existing cursor-line fallback and row-padding semantics;
non-cursor spans may inherit their containing line's style. It is not a blanket
style applied to the whole buffer. Both rendering APIs share one implementation.

## Mermaid pipeline

`peri_tui_components::mermaid` owns the pure Mermaid pipeline:

| Module | Responsibility |
| --- | --- |
| `stream` | confirms complete statements from streamed source |
| `frame` | carries rendered lines, clipping metadata and bounded errors |
| `engine` | renders trusted prefixes, final diagrams and full detail views |
| `limu_backend` | parses and lays out diagrams with limu, then draws them with limu-ascii |
| `overview` | derives groups, cross-group edges and path summaries for large flowcharts |
| `layout` | shares geometry by source, exact width, engine version and layout params |
| `preview` | trusted-prefix state machine, 80 ms commit coalescing, cancellation and version checks |
| `fence` | fence metadata and stable graph identity (`session + message + open_start`) |

The component's Markdown parser scans the original CommonMark fences with
`pulldown-cmark` 0.12. The
application chooses widths from its viewport, dispatches due jobs to its
background worker, colors/wraps lines and owns panels, focus and i18n. The worker
executes `engine::render_inline` or `engine::render_final` and returns the result through
`PreviewEngine::complete`; only results matching session, graph, prefix version
and layout params are published. The Mermaid pipeline declares no globals,
threads or timers.

## Boundary checks

CI and pre-commit run `python3 scripts/test-tui-components.py` and
`python3 scripts/check-tui-components.py`. These checks require Python 3.11+
for the standard-library TOML parser; select that `python3` on PATH. They cover
all direct dependency tables and source patterns, not macro expansion or a
transitive dependency audit. Approved direct dependencies are presentation
primitives plus the presentation-only workspace crates `peri-genui` and
`peri-theme`; application crates are still rejected, and approved path
dependencies must point at `../<package>`. Renderer-level `static` caches
(OnceLock/LazyLock/thread-local counters) are allowlisted per file with a
reason; `static mut` and `lazy_static!`/`atom!` are rejected everywhere. The
component depends on ratatui-kit without its optional `full` feature; workspace
feature unification is not an isolation test.

## Scope of this extraction

Spinner labels and modes remain in `peri-tui` because they encode business activity.
The same holds for the shimmered title text and its "which group is working" decision;
`shimmer_spans` only turns the host-supplied phase and colors into styled spans.
Panel registries, popups, transcript/tool projections and orchestration remain
application components. This is an initial extraction, not certification that
all obsolete TUI code has been removed. Full application build and visual/E2E
acceptance are required before merging; see delivery evidence for current blockers.
