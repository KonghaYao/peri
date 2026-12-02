"""Production transcript terminal acceptance scenarios."""

import base64
import json
import re
from pathlib import Path
from wcwidth import wcswidth
from transcript_pty_support import Session, EXPECTED_MARKDOWN, stable_body


def rich_case(binary, output, no_color):
    name = "detail-rich-" + ("mono" if no_color else "color")
    session = Session(binary, Path(output) / name, True, no_color, width=60, rich=True)
    checks = []

    def check(label, passed, evidence=None):
        checks.append(dict(check=label, passed=bool(passed), evidence=evidence))
        return bool(passed)

    def snap(name):
        session.snapshot(name)
        return session.body()

    try:
        session.send(b"\x1b[F")
        session.pump(0.8)
        session.send(b"\x1b[F")
        before = snap("wide-diagram-in-panel")
        check(
            "wide diagram fixture is visible in panel",
            "Wide diagram acceptance" in before,
        )
        node = session.locate("Wide Alpha")
        if check("wide Mermaid graph is rendered inline", node is not None):
            x, y = node
            session.send((f"\x1b[<69;{x+1};{y+1}M" * 4).encode())
            after = snap("inline-mermaid-wheel-right")
            check(
                "panel inline Mermaid Shift-wheel moves horizontal viewport",
                stable_body(before) != stable_body(after) and "View diagram" in after,
            )
            session.send(b"\t" + b"\x1b[C" * 5)
            keyboard = snap("inline-mermaid-keyboard-right")
            check(
                "panel selected Mermaid Right key moves horizontal viewport",
                stable_body(keyboard) != stable_body(after),
            )
        arrow = session.locate("◄")
        if check("inline horizontal scrollbar is visible", arrow is not None):
            x, y = arrow
            if no_color:
                right = next(
                    i
                    for i in range(x + 1, session.screen.columns)
                    if session.screen.buffer[y][i].data == "►"
                )
                cells = [session.screen.buffer[y][i] for i in range(x + 1, right)]
                shapes = {(cell.data, cell.reverse, cell.underscore) for cell in cells}
                check(
                    "NO_COLOR horizontal thumb stays distinguishable",
                    len(shapes) > 1,
                    sorted(shapes),
                )
            before_bar_drag = session.body()
            session.drag(
                (session.screen.columns - 7, y),
                (x + 2, y),
                "during-horizontal-bar-drag",
            )
            dragged = snap("inline-mermaid-bar-drag")
            check(
                "panel inline Mermaid scrollbar drag changes graph viewport",
                stable_body(dragged) != stable_body(before_bar_drag),
            )
        parent = snap("before-nested-open")
        nested = session.locate("Nested acceptance grandchild")
        if check("nested child header visible in own panel", nested is not None):
            session.click(*nested)
            child = snap("nested-grandchild-open")
            check(
                "nested click opens unique grandchild body",
                "Grandchild unique nested body marker" in child
                and "Nested acceptance grandchild" in "\n".join(child.splitlines()[:3])
                and "[pty-grandchild]" in "\n".join(child.splitlines()[:3]),
            )
            session.send(b"\x1b")
            returned = snap("nested-parent-return")
            check(
                "nested Esc restores exact parent viewport",
                stable_body(returned) == stable_body(parent),
            )
        return dict(case=name, passed=all(c["passed"] for c in checks), checks=checks)
    finally:
        session.close()


def image_case(binary, output, no_color, origin="assistant"):
    name = ("detail-tool-image-" if origin == "tool" else "detail-image-") + (
        "mono" if no_color else "color"
    )
    session = Session(
        binary, Path(output) / name, True, no_color, image=True, image_origin=origin
    )
    checks = []

    def check(label, passed, evidence=None):
        checks.append(dict(check=label, passed=bool(passed), evidence=evidence))
        return bool(passed)

    def snap(label):
        session.snapshot(label)
        return session.body()

    try:
        session.send(b"\x1b[F")
        session.pump(1)
        session.send(b"\x1b[F")
        if origin == "tool":
            header = session.locate("Tool-origin pixel acceptance")
            if check(
                "production tool-output event projects own tool card",
                header is not None,
            ):
                session.click(*header)
                session.pump(0.7)
                session.send(b"\x1b[F")
        parent = snap("child-inline-pixel-image")
        start, end = session.bounds()
        placeholders = [
            (x, y)
            for y in range(start, end)
            for x in range(session.screen.columns)
            if "\U0010eeee" in session.screen.buffer[y][x].data
        ]
        check(
            "actual Kitty placeholders appear within child viewport",
            bool(placeholders),
            len(placeholders),
        )
        frames = []
        current = None
        for header, payload in re.findall(
            rb"\x1b_G([^;]*);(.*?)\x1b\\", session.raw, re.S
        ):
            fields = dict(v.split(b"=", 1) for v in header.split(b",") if b"=" in v)
            if fields.get(b"a") == b"T":
                current = [fields, bytearray()]
            if current is None:
                continue
            current[1].extend(base64.b64decode(payload))
            if fields.get(b"m") == b"0":
                frames.append(current)
                current = None
        valid = []
        valid_ids = set()
        from PIL import Image

        for i, (fields, pixels) in enumerate(frames):
            if fields.get(b"f") != b"32":
                continue
            width, height = int(fields[b"s"]), int(fields[b"v"])
            if len(pixels) != width * height * 4:
                continue
            decoded = Image.frombytes("RGBA", (width, height), bytes(pixels))
            decoded.save(session.directory / f"actual-kitty-pixels-{i}.png")
            corners = [decoded.getpixel((0, 0)), decoded.getpixel((width - 1, 0))]
            if corners == [(255, 0, 0, 255), (0, 0, 255, 255)]:
                valid.append([width, height, len(pixels)])
                valid_ids.add(int(fields[b"i"]))
        check(
            "emitted Kitty APC decodes to actual red-blue RGBA pixels",
            bool(valid),
            valid,
        )
        placeholder_colors = {session.screen.buffer[y][x].fg for x, y in placeholders}
        check(
            "child placeholders bind to the transmitted image ID",
            any(
                f"{image_id & 0xFFFFFF:06x}" in placeholder_colors
                for image_id in valid_ids
            ),
            dict(
                image_ids=sorted(valid_ids),
                placeholder_colors=sorted(placeholder_colors),
            ),
        )
        if check("child pixel image has actual action geometry", bool(placeholders)):
            session.click(*placeholders[len(placeholders) // 2])
            viewer = session.snapshot("image-viewer-open")
            check(
                "child image action opens correct source viewer",
                "Image viewer" in viewer
                and ("uploaded image" if origin == "tool" else "pixel-source.png")
                in viewer,
            )
            session.send(b"\x1b")
            returned = snap("image-viewer-return")
            check(
                "image viewer Esc restores exact child viewport",
                stable_body(returned) == stable_body(parent),
            )
        session.send(b"\x1b[H")
        snap("image-scrolled-offscreen")
        start, end = session.bounds()
        check(
            "offscreen image leaves no child placeholders",
            not any(
                "\U0010eeee" in session.screen.buffer[y][x].data
                for y in range(start, end)
                for x in range(session.screen.columns)
            ),
        )
        return dict(
            case=name,
            passed=all(c["passed"] for c in checks),
            checks=checks,
            limitation="pyte renders text cells; actual Kitty protocol payload is decoded and inspected separately, not natively rendered by pyte",
        )
    finally:
        session.close()
