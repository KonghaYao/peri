#!/usr/bin/env python3
"""Real Linux PTY and VT emulation support for transcript acceptance."""

import base64
import codecs
import re
import fcntl
import json
import os
from pathlib import Path
import pty
import select
import signal
import struct
import subprocess
import sys
import termios
import time

import pyte
from wcwidth import wcswidth

TEST = "terminal_acceptance_test::production_app_shell_pty"
FIXTURE_SOURCE = (
    Path(__file__).resolve().parents[1] / "peri-tui/src/terminal_acceptance_test.rs"
)
ARTIFACTS = json.loads(
    re.search(r'let artifacts = ("(?:[^"\\]|\\.)*");', FIXTURE_SOURCE.read_text())[1]
)
HISTORY = "".join(
    f"Reading row {n:02}: 中文🙂 stable reading anchor and a sufficiently long sentence to wrap at narrow widths.\n\n"
    for n in range(18)
)
EXPECTED_MARKDOWN = ARTIFACTS + "\n" + HISTORY


def stable_body(text):
    normalized = re.sub("[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏]", "*", text)
    normalized = normalized.replace("[View diagram]", "View diagram  ")
    lines = []
    for line in normalized.splitlines():
        if ("Read" in line and "Inspect" in line) or "Acceptance child" in line:
            line = re.sub(r"\d+(?:\.\d+)?(?:ms|s|m)(?=\s*[▲▼]?\s*$)", "<elapsed>", line)
        # The reserved first cell is a focus gutter, not reading content.
        lines.append(line[1:].rstrip() if line else line)
    return "\n".join(lines)


class TerminalScreen(pyte.Screen):
    def draw(self, data):
        super().draw(data)
        # pyte 0.8.2 leaves a stale continuation cell behind when a write
        # replaces only the left half of a wide glyph. A terminal clears
        # the displaced half with the current erase background.
        x = self.cursor.x
        line = self.buffer[self.cursor.y]
        if (0 < x < self.columns and line[x].data == ""
                and wcswidth(line[x - 1].data) != 2):
            line[x] = self.cursor.attrs._replace(data=" ")

    # pyte has no alternate-screen storage. Each fixture enters fullscreen once;
    # clear that screen on entry, as xterm does, to avoid libtest header residue.
    def set_mode(self, *modes, **kwargs):
        if kwargs.get("private") and any(mode in (1047, 1049) for mode in modes):
            self.reset()
        return super().set_mode(*modes, **kwargs)


class Session:
    def __init__(
        self,
        binary,
        directory,
        detail=False,
        no_color=False,
        width=100,
        rich=False,
        process=False,
        image=False,
        image_origin="assistant",
        test=TEST,
    ):
        self.detail = detail
        self.directory = Path(directory)
        self.directory.mkdir(parents=True, exist_ok=True)
        self.master, slave = pty.openpty()
        fcntl.ioctl(
            slave,
            termios.TIOCSWINSZ,
            struct.pack("HHHH", 40, width, width * 9, 40 * 18),
        )
        env = dict(
            os.environ,
            TERM="xterm-256color",
            COLORTERM="truecolor",
            LANG="C.UTF-8",
            SSH_TTY=os.ttyname(slave),
        )
        env.pop("NO_COLOR", None)
        if no_color:
            env["NO_COLOR"] = "1"
        env["PERI_PTY_CONTROL"] = str(self.directory / "control")
        env["PERI_PTY_TIMING_LOG"] = str(self.directory / "perf-render.log")
        env["PERI_RENDER_TIMING"] = "1"
        if image:
            from PIL import Image, ImageDraw

            source = Image.new("RGBA", (64, 32), (255, 0, 0, 255))
            ImageDraw.Draw(source).rectangle((32, 0, 63, 31), fill=(0, 0, 255, 255))
            image_path = self.directory / "pixel-source.png"
            source.save(image_path)
            env["PERI_PTY_IMAGE"] = str(image_path)
            env["PERI_PTY_IMAGE_ORIGIN"] = image_origin
            env["PERI_IMAGE"] = "kitty"
        else:
            env.pop("PERI_PTY_IMAGE", None)
            env.pop("PERI_PTY_IMAGE_ORIGIN", None)
            env["PERI_IMAGE"] = "off"
        if process:
            env["PERI_PTY_PROCESS"] = "1"
        else:
            env.pop("PERI_PTY_PROCESS", None)
        if rich:
            env["PERI_PTY_RICH"] = "1"
        else:
            env.pop("PERI_PTY_RICH", None)
        if detail:
            env["PERI_PTY_DETAIL"] = "1"
        else:
            env.pop("PERI_PTY_DETAIL", None)

        def setup():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        self.proc = subprocess.Popen(
            [binary, "--ignored", "--exact", test, "--nocapture"],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env=env,
            preexec_fn=setup,
        )
        os.close(slave)
        self.screen = TerminalScreen(width, 40)
        self.screen.write_process_input = lambda data: os.write(
            self.master, data.encode()
        )
        self.stream = pyte.Stream(self.screen)
        self.decoder = codecs.getincrementaldecoder("utf-8")("replace")
        self.raw = bytearray()
        self.vt_pending = b""
        self.pump(2)

    def pump(self, seconds=0.35):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            readable, _, _ = select.select(
                [self.master], [], [], min(0.05, max(0, deadline - time.monotonic()))
            )
            if readable:
                try:
                    data = os.read(self.master, 65536)
                except OSError:
                    break
                if not data:
                    break
                self.raw.extend(data)
                self.feed_terminal(data)

    def feed_terminal(self, data):
        # Kitty APC carries pixels, not printable terminal text. Keep exact bytes
        # in raw, decode those separately, and emulate the remaining VT stream.
        self.vt_pending += data
        while self.vt_pending:
            pos = self.vt_pending.find(b"\x1b_G")
            if pos < 0:
                keep = (
                    2
                    if self.vt_pending.endswith(b"\x1b_")
                    else 1 if self.vt_pending.endswith(b"\x1b") else 0
                )
                printable = self.vt_pending[:-keep] if keep else self.vt_pending
                self.vt_pending = self.vt_pending[-keep:] if keep else b""
                self.stream.feed(self.decoder.decode(printable))
                return
            self.stream.feed(self.decoder.decode(self.vt_pending[:pos]))
            self.vt_pending = self.vt_pending[pos:]
            end = self.vt_pending.find(b"\x1b\\", 3)
            if end < 0:
                return
            self.vt_pending = self.vt_pending[end + 2 :]

    def send(self, data):
        os.write(self.master, data)
        self.pump()

    def resize(self, width, height=40):
        self.screen.resize(height, width)
        fcntl.ioctl(
            self.master,
            termios.TIOCSWINSZ,
            struct.pack("HHHH", height, width, width * 9, height * 18),
        )
        os.kill(self.proc.pid, signal.SIGWINCH)
        self.pump(0.7)

    def click(self, x, y):
        self.send(f"\x1b[<0;{x+1};{y+1}M\x1b[<0;{x+1};{y+1}m".encode())

    def display(self):
        result = []
        for y in range(self.screen.lines):
            line, remaining = "", 0
            for x in range(self.screen.columns):
                data = self.screen.buffer[y][x].data
                if remaining:
                    remaining -= 1
                    continue
                line += data or " "
                remaining = max(0, wcswidth(data) - 1)
            result.append(line)
        return result

    def bounds(self):
        lines = self.display()
        if self.detail:
            title = next(
                (i for i, line in enumerate(lines) if "SubAgent Detail" in line), None
            )
            if title is None:
                return (0, 0)
            end = next(
                (
                    i
                    for i in range(title + 1, len(lines))
                    if lines[i].startswith("─")
                    and lines[i].count("─") > self.screen.columns // 2
                ),
                len(lines),
            )
            return title + 1, end
        end = next(
            (
                i
                for i, line in enumerate(lines)
                if line.startswith("─") and line.count("─") > self.screen.columns // 2
            ),
            len(lines),
        )
        return 0, end

    def body(self):
        start, end = self.bounds()
        return "\n".join(self.display()[start:end])

    def locate(self, label, scoped=True):
        start, end = self.bounds() if scoped else (0, self.screen.lines)
        for y in range(start, end):
            line = self.display()[y]
            if label in line:
                return wcswidth(line[: line.index(label)]), y
        return None

    def clipboard(self):
        return [
            base64.b64decode(v).decode("utf-8", "replace")
            for v in re.findall(rb"\x1b\]52;c;([^\x07]*)\x07", self.raw)
        ]

    def drag(self, start, end, name="during-drag"):
        x, y = start
        self.send(f"\x1b[<0;{x+1};{y+1}M".encode())
        self.snapshot(name + "-down")
        x, y = end
        self.send(f"\x1b[<32;{x+1};{y+1}M".encode())
        self.snapshot(name)
        self.send(f"\x1b[<0;{x+1};{y+1}m".encode())

    def snapshot(self, name):
        text = "\n".join(self.display())
        (self.directory / f"{name}.txt").write_text(text)
        cells = [
            [
                dict(char=self.screen.buffer[y][x]._asdict())
                for x in range(self.screen.columns)
            ]
            for y in range(self.screen.lines)
        ]
        (self.directory / f"{name}.json").write_text(
            json.dumps(cells, ensure_ascii=False)
        )
        try:
            from PIL import Image, ImageDraw, ImageFont

            font = ImageFont.truetype("DejaVuSansMono.ttf", 14)
            cjk = ImageFont.truetype("NotoSansCJK-Regular.ttc", 14)
            symbols = ImageFont.truetype("DejaVuSans.ttf", 14)
            bold_font = ImageFont.truetype("DejaVuSansMono-Bold.ttf", 14)
            italic_font = ImageFont.truetype("DejaVuSansMono-Oblique.ttf", 14)
            image = Image.new(
                "RGB", (self.screen.columns * 9, self.screen.lines * 18), "#171717"
            )
            draw = ImageDraw.Draw(image)

            def color(value, fallback):
                named = {
                    "black": "#171717",
                    "red": "#cd5555",
                    "green": "#55cd55",
                    "brown": "#cdcd55",
                    "blue": "#5555cd",
                    "magenta": "#cd55cd",
                    "cyan": "#55cdcd",
                    "white": "#dddddd",
                    "brightblack": "#777777",
                }
                return named.get(value, "#" + value if len(value) == 6 else fallback)

            for y in range(self.screen.lines):
                for x in range(self.screen.columns):
                    cell = self.screen.buffer[y][x]
                    fg, bg = color(cell.fg, "#dddddd"), color(cell.bg, "#171717")
                    if cell.reverse:
                        fg, bg = bg, fg
                    draw.rectangle((x * 9, y * 18, x * 9 + 8, y * 18 + 17), fill=bg)
            for y in range(self.screen.lines):
                for x in range(self.screen.columns):
                    cell = self.screen.buffer[y][x]
                    fg, bg = color(cell.fg, "#dddddd"), color(cell.bg, "#171717")
                    if cell.reverse:
                        fg, bg = bg, fg
                    draw.text(
                        (x * 9, y * 18),
                        cell.data,
                        fill=fg,
                        font=(
                            cjk
                            if cell.data and 0x2E80 <= ord(cell.data[0]) <= 0x9FFF
                            else (
                                symbols
                                if cell.data and ord(cell.data[0]) > 127
                                else (
                                    bold_font
                                    if cell.bold
                                    else italic_font if cell.italics else font
                                )
                            )
                        ),
                    )
                    if cell.underscore:
                        draw.line((x * 9, y * 18 + 16, x * 9 + 8, y * 18 + 16), fill=fg)
            image.save(self.directory / f"{name}.png")
        except (ImportError, OSError):
            pass
        return text

    def close(self):
        self.send(b"\x03")
        self.send(b"\x03")
        self.pump(0.5)
        if self.proc.poll() is None:
            self.proc.terminate()
        try:
            self.proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
        (self.directory / "terminal.ansi").write_bytes(self.raw)
        os.close(self.master)
