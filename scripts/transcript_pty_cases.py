"""Production transcript terminal acceptance scenarios."""

import base64
import json
import os
import re
from pathlib import Path
from wcwidth import wcswidth
from transcript_pty_support import Session, EXPECTED_MARKDOWN, stable_body


def case(binary, output, detail, no_color):
    name = f'{"detail" if detail else "main"}-{"mono" if no_color else "color"}'
    session = Session(binary, Path(output) / name, detail, no_color)
    checks = []

    def check(label, passed, evidence=None):
        checks.append(dict(check=label, passed=bool(passed), evidence=evidence))
        return bool(passed)

    def snapshot(label):
        session.snapshot(label)
        return session.body()

    def home():
        session.send(b"\x1b[H" if detail else b"\x1b[1;5H")

    def end():
        session.send(b"\x1b[F" if detail else b"\x1b[1;5F")

    def first_reading():
        m = re.search(r"Reading row (\d+)", session.body())
        return int(m[1]) if m else None

    def tool_duration():
        for line in session.body().splitlines():
            if "Read" in line and "Inspect" in line:
                match = re.search(r"(\d+(?:\.\d+)?(?:ms|s|m))\s*[▲▼]?\s*$", line)
                if match:
                    return match[1]
        return None

    def complete_reading_rows():
        start, stop = session.bounds()
        content_col = 3 if session.screen.columns < 60 else 4
        text = "".join(
            "".join(
                session.screen.buffer[y][x].data
                for x in range(content_col, session.screen.columns - 1)
            ).rstrip()
            for y in range(start, stop)
        )
        compact = re.sub(r"\s+", "", text)
        markers = list(re.finditer(r"Readingrow(\d{2}):", compact))
        comparisons = []
        for marker, following in zip(markers, markers[1:]):
            number = int(marker[1])
            expected = re.sub(
                r"\s+",
                "",
                f"Reading row {number:02}: 中文🙂 stable reading anchor and a sufficiently long sentence to wrap at narrow widths.",
            )
            actual = compact[marker.start() : following.start()]
            comparisons.append(
                dict(
                    row=number,
                    passed=actual == expected,
                    actual=actual if actual != expected else None,
                )
            )
        return comparisons

    def tool_glyph():
        return next(
            (
                c
                for line in session.body().splitlines()
                if "Read" in line and "Inspect" in line
                for c in line
                if c in "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏"
            ),
            None,
        )

    try:
        snapshot("initial")
        check("production fixture alive", session.proc.poll() is None)
        check("surface viewport present", session.bounds()[1] > session.bounds()[0])
        end()
        if not detail:
            # This surface is idle. Count actual AppShell frames so an unrelated
            # global input handler cannot silently double the cost of every tick.
            timing = session.directory / "perf-render.log"
            before = timing.stat().st_size
            bottom = first_reading()
            ticks = 4
            for _ in range(ticks):
                session.send(b"\x1b[<64;20;10M")
            earlier = first_reading()
            for _ in range(ticks):
                session.send(b"\x1b[<65;20;10M")
            returned = first_reading()
            with timing.open("rb") as log:
                log.seek(before)
                frames = log.read().count(b'phase="message-body-total"')
            check(
                "wheel moves up and back without a second repaint per tick",
                None not in (bottom, earlier, returned)
                and earlier < bottom == returned
                and 2 * ticks <= frames <= 2 * ticks + 2,
                dict(bottom=bottom, earlier=earlier, returned=returned, frames=frames),
            )
        if detail:
            start, stop = session.bounds()
            lines = session.display()
            for y in reversed(range(start, stop)):
                match = re.search(r"▸\s+Read\b", lines[y])
                if match:
                    session.click(wcswidth(lines[y][: match.start()]), y)
                    break
            end()
        snapshot("running-tool-visible")
        check(
            "running tool visible in own surface",
            "Read" in session.body() and "Inspect" in session.body(),
        )
        copy = session.locate("Copy")
        if check("copy action visible in own surface", copy is not None):
            before = len(session.clipboard())
            session.click(*copy)
            snapshot("after-md-copy")
            copied = session.clipboard()[before:]
            check(
                "markdown copy delivers canonical assistant text",
                EXPECTED_MARKDOWN in copied,
                [len(v) for v in copied],
            )
        session.pump(0.3)
        snapshot("tick-a")
        glyph_a = tool_glyph()
        duration_a = tool_duration()
        session.pump(1.2)
        snapshot("tick-b")
        glyph_b = tool_glyph()
        duration_b = tool_duration()
        if detail:
            observed_glyphs = [glyph_a, glyph_b]
            if glyph_a == glyph_b:
                session.pump(0.17)
                observed_glyphs.append(tool_glyph())
                snapshot("tick-c")
            check(
                "idle background child elapsed time advances",
                duration_a is not None
                and duration_b is not None
                and duration_a != duration_b,
                [duration_a, duration_b],
            )
            check(
                "idle background child spinner advances",
                all(glyph is not None for glyph in observed_glyphs)
                and len(set(observed_glyphs)) > 1,
                observed_glyphs,
            )
        home()
        snapshot("top")
        if detail:
            check(
                "child identity and viewport rows visible",
                "Acceptance child" in session.body()
                and "[pty-child]" in session.body()
                and "Inspect nested child transcript" in session.body(),
            )
        start, stop = session.bounds()
        styled = [
            session.screen.buffer[y][x]
            for y in range(start, stop)
            for x in range(session.screen.columns)
        ]
        metrics = dict(
            color_cells=sum(c.fg != "default" or c.bg != "default" for c in styled),
            bold_cells=sum(c.bold for c in styled),
            italic_cells=sum(c.italics for c in styled),
        )
        check(
            "NO_COLOR strips colors / color mode keeps colors",
            metrics["color_cells"] == 0 if no_color else metrics["color_cells"] > 0,
            metrics,
        )
        check(
            "bold and italic modifiers retained",
            metrics["bold_cells"] > 0 and metrics["italic_cells"] > 0,
            metrics,
        )
        add = session.locate("add")
        if check("genui button visible in own surface", add is not None):
            check("initial genui count is one", "count=1" in session.body())
            session.click(*add)
            snapshot("genui-after-click")
            check(
                "own genui button increments own count",
                "count=2" in session.body() and "count=1" not in session.body(),
            )
        reading = session.locate("Acceptance bold")
        if check("selectable text visible in own surface", reading is not None):
            before = len(session.clipboard())
            x, y = reading
            session.drag((x, y), (x + 10, y), "during-selection-drag")
            snapshot("after-selection-copy")
            copied = session.clipboard()[before:]
            check(
                "selection drag copies exact selected text",
                "Acceptance" in copied,
                copied,
            )
            selection_cells = json.loads(
                (session.directory / "during-selection-drag.json").read_text()
            )
            if no_color:
                check(
                    "NO_COLOR selection retains reverse modifier",
                    all(
                        cell["char"]["reverse"]
                        for cell in selection_cells[y][x : x + 10]
                    ),
                )
        diagram = session.locate("View diagram")
        if check("mermaid view action visible in own surface", diagram is not None):
            before_diagram = session.body()
            session.click(*diagram)
            opened = session.snapshot("diagram-open")
            check(
                "mermaid action opens actual diagram panel",
                " Diagram " in opened and "A" in opened and "B" in opened,
            )
            session.send(b"\x1b")
            returned = snapshot("diagram-return")
            check(
                "mermaid return preserves reading position and genui state",
                "count=2" in returned
                and "Acceptance bold" in returned
                and stable_body(returned) == stable_body(before_diagram),
            )
        home()
        session.send(b"\x1b[6~" if detail else b"\x1b[1;5B" * 24)
        if detail and os.environ.get("PERI_PTY_CONTINUATION_ANCHOR") == "1":
            for _ in range(8):
                first_line = session.body().splitlines()[0]
                if "w widths." in first_line and "Reading row" not in first_line:
                    break
                session.send(b"\x1b[B")
            check(
                "explicit wrapped continuation is anchored before resize",
                "w widths." in session.body().splitlines()[0]
                and "Reading row" not in session.body().splitlines()[0],
                session.body().splitlines()[0],
            )
        before_resize_body = snapshot("reading-before-resize")
        anchor = first_reading()
        check("reading anchor exists before resize", anchor is not None, anchor)
        for n, width in enumerate([59, 60, 100, 30, 100]):
            session.resize(width)
            snapshot(f"resize-{n}-{width}")
            current = first_reading()
            check(
                f"resize {width} preserves logical reading row",
                current == anchor,
                [anchor, current],
            )
            lines = session.display()[session.bounds()[0] : session.bounds()[1]]
            check(
                f"resize {width} has no terminal column overflow",
                bool(lines) and all(wcswidth(line) <= width for line in lines),
                max(map(wcswidth, lines), default=0),
            )
            complete_rows = complete_reading_rows()
            check(
                f"resize {width} preserves complete semantic row text without clipping",
                bool(complete_rows) and all(row["passed"] for row in complete_rows),
                complete_rows,
            )
            check(
                f"resize {width} keeps visible readable text",
                any("Reading row" in line for line in lines),
            )
        check(
            "100-column roundtrip restores exact reading viewport",
            stable_body(session.body()) == stable_body(before_resize_body),
            dict(
                before=before_resize_body.splitlines()[0],
                after=session.body().splitlines()[0],
            ),
        )
        before_append = first_reading()
        (session.directory / "control").write_text("append")
        session.pump(0.7)
        snapshot("after-new-content-while-reading")
        check(
            "new content preserves scrolled reading row",
            first_reading() == before_append,
            [before_append, first_reading()],
        )
        indicator = session.locate("New output")
        if check("new-output indicator appears in own viewport", indicator is not None):
            start, stop = session.bounds()
            check(
                "new-output indicator occupies viewport bottom row",
                indicator[1] == stop - 1,
                dict(row=indicator[1], viewport_bottom=stop - 1),
            )
            session.click(*indicator)
            snapshot("after-new-output-indicator-click")
            check(
                "new-output indicator click reveals appended own content",
                "PTY appended child output marker" in session.body(),
            )
            check(
                "new-output indicator disappears at content bottom",
                session.locate("New output") is None,
            )
        home()
        end()
        before_drag = snapshot("after-navigation")
        check(
            "End reveals actual appended content in own surface",
            "PTY appended child output marker" in session.body(),
        )
        x = session.screen.columns - 1
        start, stop = session.bounds()
        tops = [
            y
            for y in range(max(0, start - 1), stop)
            if session.screen.buffer[y][x].data == "▲"
        ]
        bottoms = [
            y for y in range(start, stop) if session.screen.buffer[y][x].data == "▼"
        ]
        if check(
            "own scrollbar geometry visible",
            bool(tops and bottoms and tops[-1] < bottoms[-1]),
        ):
            if no_color:
                cells = [
                    session.screen.buffer[y][x]
                    for y in range(tops[-1] + 1, bottoms[-1])
                ]
                shapes = {(cell.data, cell.reverse, cell.underscore) for cell in cells}
                check(
                    "NO_COLOR vertical thumb stays distinguishable",
                    len(shapes) > 1,
                    sorted(shapes),
                )
            session.drag(
                (x, (tops[-1] + bottoms[-1]) // 2),
                (x, tops[-1] + 1),
                "during-scrollbar-drag",
            )
            after_drag = snapshot("after-scrollbar-drag")
            check(
                "own scrollbar drag changes own viewport",
                stable_body(before_drag) != stable_body(after_drag),
            )
        check("fixture stays alive through events", session.proc.poll() is None)
        return dict(case=name, passed=all(c["passed"] for c in checks), checks=checks)
    finally:
        session.close()


def process_case(binary, output):
    """Drive identical background events through chat and detail, then compare states."""
    name = "detail-process"
    checks = []
    observations = []

    def check(label, passed, evidence=None):
        checks.append(dict(check=label, passed=bool(passed), evidence=evidence))
        return bool(passed)

    for detail in [False, True]:
        surface = "detail" if detail else "main"
        session = Session(binary, Path(output) / name / surface, detail, process=True)
        states = []

        def observe(label):
            session.snapshot(label)
            body = session.body()
            # Compare semantic content while ignoring panel chrome and focus gutters.
            rows = re.findall(
                r"Thought · Read|Thought for \d+s · \d+ lines|fixture\.txt|"
                r"(?:First|Second) private fixture marker|Tool result marker|Visible final prose|Thinking…",
                body,
            )
            states.append([re.sub(r"for \d+s", "for <duration>", r) for r in rows])
            return rows

        def click(label):
            pos = session.locate(label)
            if check(f"{surface} finds {label}", pos is not None):
                session.click(*pos)

        try:
            title = "Thought · Read"
            prose = "Visible final prose"
            first = "First private fixture marker"
            second = "Second private fixture marker"
            collapsed = observe("collapsed")
            check(
                f"{surface} keeps the final thought with prose after the process group",
                len(collapsed) == 3
                and collapsed[0] == title
                and collapsed[1].startswith("Thought for ")
                and collapsed[2] == prose,
                collapsed,
            )
            click("Thought for ")
            rows = observe("final-open")
            check(
                f"{surface} opens only the final thought",
                second in rows and first not in rows,
                rows,
            )
            click("Thought for ")
            click(title)
            rows = observe("members")
            thoughts = [r for r in rows if r.startswith("Thought for ")]
            check(
                f"{surface} both thoughts finished, each member starts collapsed",
                len(thoughts) == 2
                and rows == [title, thoughts[0], "fixture.txt", thoughts[1], prose],
                rows,
            )
            session.pump(1.2)
            check(
                f"{surface} previous thought durations stay fixed",
                observe("later") == rows,
            )
            click("Thought for ")
            rows = observe("first-open")
            check(
                f"{surface} expands only first thought",
                first in rows and second not in rows,
                rows,
            )
            click("fixture.txt")
            rows = observe("tool-open")
            check(
                f"{surface} independently expands tool",
                first in rows and second not in rows and "Tool result marker" in rows,
                rows,
            )
            click(title)
            check(f"{surface} closes entire group", observe("closed") == collapsed)
            click(title)
            check(f"{surface} restores member choices", observe("reopened") == rows)
            observations.append(states)
        finally:
            session.close()
    check(
        "chat and detail display the same process at every step",
        observations[0] == observations[1],
    )
    return dict(case=name, checks=checks, passed=all(c["passed"] for c in checks))
