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


def wait_for_text(session, label):
    deadline = time.monotonic() + 4
    while not session.locate(label, scoped=False):
        if session.proc.poll() is not None or time.monotonic() > deadline:
            raise AssertionError(f"missing {label!r}\n{session.snapshot('failed')}")
        session.pump(0.05)


def check(session):
    def wait_for(label):
        wait_for_text(session, label)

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
    session.resize(88, 28)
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
    wait_for(SECOND)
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


LONG_TEST = "terminal_quest_test::long_thread_pty"
PROMPT = "我想做个离线阅读清单，周末能做完吗？"
MORE = "换电脑时怎么搬过去？"


def long_thread(session, quest):
    """Read the same conversation in both surfaces, then submit another follow-up."""
    def capture(name):
        frame = session.snapshot(name)
        assert session.proc.poll() is None and "模拟数据" in frame, frame
        assert not any(token in frame for token in ("[replay:", "[Q2]", "> Quest:", "│  Peri ", "│  我   ")), frame
        return frame

    def click(label):
        pos = session.locate(label)
        assert pos is not None, session.snapshot("failed-click")
        session.click(*pos)

    def assert_reader(frame, count):
        assert "灯下十页" not in frame and "返回列表" in frame, frame
        assert PROMPT in frame and f"{count} 条回复" in frame, frame
        assert frame.index("返回列表") < frame.index(PROMPT), frame

    def visible_cell(c):
        # Erased CJK cells can retain the old ink color. Do not discard
        # background fills, underlines, or any visible glyph attributes.
        if (c.data in ("", " ") and c.bg == "default"
                and not (c.reverse or c.underscore or c.strikethrough)):
            return None
        return c

    def body_rows(first, last):
        start = session.locate(first)[1]
        end = session.locate(last)[1]
        assert end > start
        return [
            [visible_cell(session.screen.buffer[y][x]) for x in range(1, session.screen.columns - 1)]
            for y in range(start, end + 1)
        ]

    session.resize(96, 36)
    session.send(b"\x1b[1;5H")
    top = capture("01-start")
    assert "灯下十页" in top and PROMPT in top, top
    if quest:
        assert "6 条回复" in top and "阅读全文" in top, top
        click("阅读全文")
    records = {}
    for name, label, last in [
        ("02-prose", "周末只做这三件事", "上看，首页怎么排"),
        ("03-table", "一张卡片放得下什么", "这样你在车上筛选"),
        ("04-code", "存成一个 reading.json 文件", "合并重复链接"),
    ]:
        for _ in range(40):
            if session.locate(label) and session.locate(last):
                break
            session.send(b"\x1b[<65;20;10M")
        frame = capture(name)
        assert label in frame and last in frame, frame
        if quest:
            assert_reader(frame, 6)
        if name == "02-prose":
            assert "浏览器里开着" in frame, frame
        records[name] = body_rows(label, last)
    session.send(b"\x1b[1;5F")
    end = capture("05-end")
    assert "周日验收清单" in end and "撤销合并" in end, end
    if quest:
        assert_reader(end, 6)
        click("☆")
        click("↩ 回复")
    session.send(b"\x1b[200~" + MORE.encode() + b"\x1b[201~")
    draft = capture("06-draft")
    assert draft.count(MORE) == 1, draft
    if quest:
        assert "↪ 周日验收清单" in draft and "★" in draft, draft
        click("发送")
    else:
        session.send(b"\r")
    wait_for_text(session, "换机前先备份")
    # No jump to the end here. A follow-up must reveal the new answer on its own.
    result = capture("07-answer")
    assert result.index(MORE) < result.index("换机前先备份"), result
    if quest:
        assert_reader(result, 7)
        click("返回列表")
        click(PROMPT)
        closed = capture("08-folded")
        assert "灯下十页" in closed and PROMPT in closed and "★" in closed, closed
        assert "阅读全文" not in closed.split(PROMPT, 1)[1] and "换机前先备份" not in closed, closed
        click(PROMPT)
        click("阅读全文")
    session.resize(54, 30)
    session.send(b"\x1b[1;5F")
    narrow = capture("09-narrow")
    assert "换机前先备份" in narrow, narrow

    # One tall terminal frame, with no stitching or independently reflowed text.
    session.resize(96, 116)
    full = capture("10-full")
    landmarks = [
        PROMPT, "周末只做这三件事", "一张卡片放得下什么",
        "还有一个容易漏掉的情况", "存成一个 reading.json 文件", "合并重复链接",
        "周日验收清单", MORE, "换机前先备份", "这次迁移就完成了",
    ]
    offsets = [full.index(label) for label in landmarks]
    assert offsets == sorted(offsets) and full.count(MORE) == 1, full
    if quest:
        assert_reader(full, 7)
        assert "★" in full, full
    else:
        assert full.index("灯下十页") < offsets[0], full
    records["10-full"] = body_rows(landmarks[1], landmarks[-1])
    assert len(records["10-full"]) == 94, full
    return records


def compare_long_threads(binary, output):
    results = {}
    for mode in ["chat", "quest"]:
        with tempfile.TemporaryDirectory() as home:
            quest = mode == "quest"
            os.environ.update(HOME=home, USERPROFILE=home, PERI_QUEST_MODE=str(int(quest)))
            session = Session(binary, os.path.join(output, mode), width=96, test=LONG_TEST)
            try:
                results[mode] = long_thread(session, quest)
            finally:
                session.close()
    for key, rows in results["chat"].items():
        other = results["quest"][key]
        assert len(other) == len(rows), (key, len(rows), len(other))
        for i, (chat, quest) in enumerate(zip(rows, other)):
            assert chat == quest, (key, i, [x for x, (a, b) in enumerate(zip(chat, quest)) if a != b])
        print(f"{key}: {len(rows)} matching rows")
    print("PASS: Chat/Quest rows match, follow-up, fold, narrow resize, all seven replies in one frame")


def stacked_quests(binary, output):
    """Check physical rows and mouse hits on the compiled, bounded list."""
    from wcwidth import wcswidth

    with tempfile.TemporaryDirectory() as home:
        os.environ.update(HOME=home, USERPROFILE=home, PERI_QUEST_MODE="1")
        session = Session(binary, output, width=96, test="terminal_quest_test::stacked_quests_pty")
        try:
            def capture(name):
                frame = session.snapshot(name)
                assert session.proc.poll() is None and "模拟数据" in frame, frame
                assert "[replay:" not in frame and "[Q" not in frame, frame
                return frame

            def row(label):
                pos = session.locate(label)
                assert pos is not None, session.snapshot("missing-label")
                return pos[1]

            def select(task, label):
                start = row(task)
                for y, text in enumerate(session.display()[start:], start):
                    if y > start and "▾" in text:
                        break
                    if label in text:
                        session.click(wcswidth(text[:text.index(label)]), y)
                        return
                raise AssertionError(session.snapshot("missing-action"))

            labels = ["给晚上的读书会", PROMPT, "帮我策划一次旧城散步", "帮我写一条借书提醒", "这批老照片"]
            session.resize(96, 51)
            session.send(b"\x1b[1;5H")
            overview = capture("01-stack")
            positions = [row(s) for s in labels]
            answers = ["灯下十页", "周日验收清单", "从车站走到河边", "还书日是周五", "最后做一次恢复演练"]
            footers = [i for i, line in enumerate(session.display()) if "↩ 回复" in line]
            assert len(footers) == len(labels), overview
            heights = [end - start + 1 for start, end in zip(positions, footers)]
            assert all(1 < h <= 8 for h in heights), heights
            print("Quest heights in rows:", heights)
            for i, (y, label) in enumerate(zip(positions, answers)):
                assert y < row(label) < footers[i], overview
                if i + 1 < len(positions):
                    assert y < positions[i + 1] <= y + 9, overview
                # Inspect actual filled cells across the header, including its
                # rightmost padding. The last terminal column is the scrollbar.
                screen = session.screen.buffer
                assert screen[y][0].bg != "default", (y, screen[y][0])
                assert all(screen[y][x].bg == screen[y][0].bg for x in range(95)), (y, overview)
                for line in range(y + 1, footers[i] + 1):
                    if line == y + 1 and i == 2:
                        assert screen[line][6].bg == screen[y][0].bg, overview
                    else:
                        assert all(screen[line][x].bg == "default" for x in range(95)), (line, overview)
            assert "雨天改走有顶的街" not in overview and "阅读全文" in overview, overview
            session.resize(96, 36)
            session.send(b"\x1b[1;5H")
            select(PROMPT, "☆")
            normal = capture("02-normal")
            assert all(label in normal for label in labels[:3]) and "★" in normal, normal
            session.send(b"\x1b[1;5F")
            end = capture("03-bottom")
            assert all(label in end for label in labels[-3:]), end
            select(labels[2], "阅读全文")
            reader = capture("04-reader")
            assert "返回列表" in reader and "从车站走到河边" in reader and labels[3] not in reader, reader
            session.send(b"\x1b[1;5F")
            tail = capture("05-reader-end")
            assert "在书店会合" in tail and "返回列表" in tail, tail
            session.click(*session.locate("返回列表"))
            restored = capture("06-return")
            assert restored.split("新建 Quest")[0] == end.split("新建 Quest")[0], restored
            select(labels[2], "↩ 回复")
            follow = "下雨的话，集合点也改一下。"
            session.send(b"\x1b[200~" + follow.encode() + b"\x1b[201~")
            draft = capture("07-draft")
            assert follow in draft and "↪" in draft, draft
            session.click(*session.locate("发送"))
            wait_for_text(session, "把集合点改在站内")
            result = capture("08-follow")
            assert result.index(follow) < result.index("把集合点改在站内") < result.index(labels[3]), result
            session.resize(54, 34)
            session.send(b"\x1b[1;5H")
            narrow = capture("09-narrow")
            assert labels[2] in narrow and "…" in narrow and "灯下十页" in narrow, narrow
            # Resizing after a wide, colored title must not leave fragments
            # of its surface behind in a body row or the scrollbar.
            surface = session.screen.buffer[row(labels[0])][0].bg
            assert surface != "default"
            for y in range(1, row(labels[3]) + 1):
                count = sum(session.screen.buffer[y][x].bg == surface for x in range(54))
                assert count in (0, 53) and session.screen.buffer[y][53].bg != surface, (y, narrow)
            session.resize(96, 36)
            session.send(b"\x1b[1;5H")
            for title in labels[:3]:
                session.click(*session.locate(title))
            folded = capture("10-folded")
            assert all(label in folded for label in labels) and "灯下十页" not in folded, folded
            print("PASS: five stacked quests, eight-row cap, header-only backgrounds, reader, "
                  "return position, inline reply, narrow resize, fold")
        finally:
            session.close()


def main():
    if sys.argv[1:2] == ["--stack"]:
        return stacked_quests(*sys.argv[2:])
    if sys.argv[1:2] == ["--long"]:
        return compare_long_threads(*sys.argv[2:])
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
