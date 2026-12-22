#!/usr/bin/env python3
"""Linux PTY acceptance. Run with peri-tui lib test binary and output directory."""
import os
import sys
import tempfile
import time

from transcript_pty_support import Session

TEST = "terminal_quest_test::quest_app_shell_pty"
FIRST = "会话导出，推荐两种格式。"
SECOND = "启动性能先看哪两个指标？"
FOLLOW = "第二种，给一个示例。"


def check(session):
    def wait_for(label):
        deadline = time.monotonic() + 4
        while not session.locate(label, scoped=False):
            if session.proc.poll() is not None or time.monotonic() > deadline:
                raise AssertionError(f"missing {label!r}\n{session.snapshot('failed')}")
            session.pump(0.05)

    def paste(text):
        session.send(b"\x1b[200~" + text.encode() + b"\x1b[201~")

    def click(label):
        pos = session.locate(label)
        assert pos is not None, session.snapshot("missing-control")
        session.click(*pos)

    def capture(name):
        display = session.snapshot(name)
        assert "UNMARKED" not in display and "[rep" not in display, display
        return display

    control = session.directory / "control"
    control.write_text("start")
    session.resize(88, 21)
    wait_for("新建 Quest")
    paste(FIRST)
    session.send(b"\r")
    wait_for(FIRST)
    paste(SECOND)
    session.send(b"\r")
    wait_for("首屏绘制时间")
    assert "Markdown" not in capture("01-prefix")
    control.write_text("next-0")
    wait_for("Markdown")
    frame = capture("02-stream")
    assert "JSONL" not in frame
    assert frame.index(FIRST) < frame.index("Markdown") < frame.index(SECOND)
    control.write_text("next-1")
    wait_for("JSONL")
    click("☆")
    click("回复")
    paste(FOLLOW)
    frame = capture("03-reply")
    assert "★" in frame and "↪" in frame and frame.count(FOLLOW) == 1
    click("发送")
    wait_for("每行一条消息")
    frame = capture("04-result")
    assert (
        frame.index(FIRST) < frame.index(FOLLOW)
        < frame.index("每行一条消息") < frame.index(SECOND)
    )
    click("已星标")
    frame = capture("05-starred")
    assert FIRST in frame and SECOND not in frame
    click(" 归档")
    assert "暂无星标" in capture("06-empty")
    click("全部")
    frame = capture("07-hidden")
    assert FIRST not in frame and SECOND in frame
    click("已归档")
    frame = capture("08-archived")
    assert FIRST in frame and SECOND not in frame and "还原" in frame
    click("还原")
    click("全部")
    frame = capture("09-restored")
    assert "★" in frame and FIRST in frame and SECOND in frame and FOLLOW in frame
    print("PASS: split prefix, out-of-order streaming, follow-up, star, archive, restore")


def main():
    binary, output = sys.argv[1:]
    with tempfile.TemporaryDirectory() as home:
        os.environ.update(HOME=home, USERPROFILE=home, PERI_QUEST_MODE="1")
        session = Session(binary, output, width=88, test=TEST)
        try:
            check(session)
        finally:
            session.close()


if __name__ == "__main__":
    main()
