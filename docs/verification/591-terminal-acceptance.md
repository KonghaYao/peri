# Issue 591 terminal acceptance

The opt-in `terminal_acceptance_test::production_app_shell_pty` fixture mounts the production `AppShell` fullscreen on a Linux PTY. It seeds display publications and sends a background tool start and completion with real PNG bytes in the tool-image cases. Rendering, clocks, focus, mouse and keyboard routing, overlays, selection, clipboard, Markdown, GenUI, Mermaid and image drawing use production code. It does not require a provider or contact a model.

Run with a built `peri-tui --lib` test executable:

```sh
python3 -m pip install pyte==0.8.2 Pillow
python3 scripts/test-transcript-pty.py /absolute/path/to/peri_tui-test-executable /tmp/peri591/terminal-results
```

Append a case-name substring such as `detail-rich` to rerun only matching cases. The runner exits nonzero when any required check fails. `report.json` records every assertion. Each case retains `terminal.ansi`, text, cell-attribute JSON and optional PNG snapshots. On the patched fixture, `perf-render.log` also captures the native `PERI_RENDER_TIMING=1` instrumentation outside the terminal stream. It runs the main transcript and SubAgent Detail with color and `NO_COLOR=1`, plus child cases for wide Mermaid, nested navigation and Kitty images from either a Markdown file or a background tool-result event.

The `detail-process` case sends two background reasoning segments without message IDs, separated by a tool call and followed by prose. It feeds the same raw entries to chat publication and the live child panel in separate PTYs. The runner compares the visible sequence through group and member clicks, checks that completed durations stay fixed across clock ticks, and reopens the group to verify that member choices survive. The paused-clock test `background_thoughts_stop_at_text_tool_and_message_boundaries` checks exact durations. Each surface has its own snapshots under `detail-process/main` or `detail-process/detail`.

The fixture's optional control-file input models an incoming display publication. It appends output to the child snapshot and live detail, advances the publication generation, and appends a main message. It does not introduce another event handler or rendering path. Rich and image cases use optional fixture environment variables; the default initial transcript stays stable for before/after comparisons.

Viewport comparisons ignore animated braille glyphs and the reserved focus gutter; they compare the actual content rows. Every child action is located strictly within the child panel chrome, so matching parent text cannot satisfy a check.

The terminal emulator is pyte. Its alternate-screen entry is cleared as in xterm; its display extraction walks terminal cells by Unicode width. Kitty APC is retained byte-for-byte in the ANSI artifact and excluded from the printable VT stream. Actual transmitted RGBA payloads are decoded into `actual-kitty-pixels-*.png` and checked against the fixture's red/blue source. This verifies production graphics output, placement placeholders and viewer interactions; pyte itself does not natively display Kitty graphics. PNG text snapshots are a view of emulator cells, not a native terminal screenshot.

The verification bundle includes a second graphics check. Replay the recorded ANSI file with Kitty 0.51.1's native screen and graphics manager. The checker validates both source RGBA and a drawable layer belonging to that image inside the child viewport, including under `NO_COLOR`.

```sh
PERI_CAPTURE=after/detail-image-color PERI_REQUIRE_PIXELS=1 kitty +runpy \
  'import runpy; runpy.run_path("native/verify_frame.py", run_name="__main__")'
```

The PTY runs the production UI with controlled inputs. Full model turns, ACP transport, persistence and canonical history fetching have separate test suites. To reproduce the original mid-paragraph resize case, run the same command with the `detail-mono` filter and `PERI_PTY_CONTINUATION_ANCHOR=1`.

## Recorded acceptance

Verified on Linux on 2026-12-02 against `99f01394`. The full `peri-tui` library suite passed 3,129 tests with seven opt-in tests ignored by the default runner. The `peri-tui-components` library passed all 620 tests. The AppShell PTY fixture ran separately. The executable built and printed its version. Clippy passed for all targets of both crates with warnings denied.

The terminal matrix covers 10 color and monochrome cases with 243 assertions. It checks 30, 59, 60 and 100 columns, scrolling and reading from a wrapped-line continuation, opening and closing two levels of child navigation, clicks on new output, background animation and elapsed time, clipboard bytes, Mermaid panning, GenUI and image viewer return. Four Kitty-native replays cover the assistant file and the tool attachment in both color modes. The native parser decoded the red/blue RGBA source and identified its graphics layer in the child panel. The verification bundle contains terminal byte streams, screenshots, native results, baseline instrumentation and performance measurements.

## Long timeline work

The regression fixture drives the main transcript and the detail panel cache with the same immutable publications. Each starts with 1,000 or 5,000 distinct assistant messages at 100 columns and a 12-row viewport. It scrolls to the tail, appends one message, replaces the tail in place, then resizes to 48 columns. The timer includes preparation and warming. Scans count slots examined by the layout update. Updates count slot materializations. The byte counter covers retained rendering data.

Run the patched fixture from the repository root:

```sh
PERI_RENDER_TIMING=1 ./scripts/cargo-rmcp-patched.sh test --locked -p peri-tui --lib \
  long_timeline_surface_work -- --nocapture --test-threads=1
```

For the comparison, apply `timeline-perf-baseline.patch` from the verification bundle to `4df1ec6b` in a separate checkout and run the same command. The baseline patch adds the same workload and counts visits in the old panel's preparation loop. It prints all measurements before the old panel fails the new suffix-scan assertion.

Five alternating pairs of unoptimized Linux test runs produced the following per-frame medians for 5,000 messages. The scan and update assertions gate the test. Elapsed times depend on the machine and load.

| Workload | Main before (ms) | Main after (ms) | Detail before (ms) | Detail after (ms) |
| --- | ---: | ---: | ---: | ---: |
| Initial preparation | 551.2 | 266.5 | 366.2 | 189.5 |
| Move the viewport to the tail | 0.264 | 0.039 | 0.029 | 0.088 |
| Idle at tail | 0.213 | 0.013 | 0.010 | 0.025 |
| Append one entry | 0.725 | 0.324 | 10.5 | 2.32 |
| Replace the last entry | 0.344 | 0.103 | 6.49 | 0.167 |
| Resize 100→48 columns | 449.9 | 142.0 | 373.4 | 156.3 |

The original panel scanned 1,001 or 5,001 slots to replace or append one message. Each patched surface scans and updates one slot at either size. A stationary frame scans and updates zero. At 5,000 messages, the detail panel's viewport move and idle frame took 88 and 25 microseconds, respectively, compared with 29 and 10 before. The shared index reuses privately owned branches during bulk reflow and preserves the previous publication when it is still referenced.

The 10,000-message detail run evicted 2,114 slots and retained 7,838,718 bytes after reopening a measured cold slot, within the 8 MiB limit. After one append at 5,000 messages, both patched surfaces retained 4,964,869 bytes. The production PTY log in `after/detail-color/perf-render.log` records `scanned=1 updated=1` for the child append and `scanned=0 updated=0` for idle frames on each surface.
