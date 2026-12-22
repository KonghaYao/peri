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


def queue_pty(binary, output, running):
    """Exercise the real composer, in-process Host and delivery notifications."""
    import json
    import re
    import threading
    from contextlib import chdir
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    from pathlib import Path
    from unittest.mock import patch

    first, follow, second = "书房刷什么颜色？", "需要刷几遍？", "周末去哪里散步？"
    books, lamp = "书架目录里有哪些书？", "阅读灯怎么选？"
    answers = {
        first: "先在窗边试一小块浅灰蓝。",
        follow: "底漆一遍，面漆两遍。",
        second: "沿河走到旧书店，下午四点出发。",
        books: "书架里有一本《小王子》。",
        lamp: "选亮度可调、没有明显频闪的台灯。",
    }
    received = []
    started, release, finish = (threading.Event() for _ in range(3))

    class Provider(BaseHTTPRequestHandler):
        def do_POST(self):
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            messages = request["messages"]
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()

            def send(delta, reason=None):
                choice = dict(index=0, delta=delta, finish_reason=reason)
                chunk = dict(id=f"chatcmpl-{id(self)}", model=request["model"],
                             object="chat.completion.chunk", created=int(time.time()), choices=[choice])
                self.wfile.write(b"data: " + json.dumps(chunk).encode() + b"\n\n")
                self.wfile.flush()

            send({"role": "assistant"})
            reason = "stop"
            if "## Quest mode" not in messages[0]["content"]:
                send({"content": "书房布置"})  # Session title, never a task.
            else:
                tasks = [m["content"] for m in messages if m["role"] == "user"
                         and re.match(r"^\[Q\w+\]", m["content"])]
                wire = tasks[-1]
                marker, body = wire.split("]", 1)
                qid = marker[1:]
                question = body.split("\n\n")[-1].strip()
                received.append((qid, question, wire))
                if question == books:
                    started.set()
                    assert release.wait(15)
                    # A real, read-only tool boundary lets the Host deliver the steer.
                    call = dict(index=0, id="call_books", type="function",
                                function=dict(name="Glob", arguments='{"pattern":"*.md"}'))
                    send({"tool_calls": [call]})
                    reason = "tool_calls"
                elif question == lamp:
                    assert any(m["role"] == "tool" and "小王子" in m["content"] for m in messages)
                    send({"content": f"[replay:{received[0][0]}] {answers[books]}\n\n[rep"})
                    assert finish.wait(15)
                    send({"content": f"lay:{qid}] {answers[lamp]}"})
                else:
                    send({"content": f"[replay:{qid}] {answers[question]}"})
            send({}, reason)
            self.wfile.write(b"data: [DONE]\n\n")

    binary, output = Path(binary).resolve(), Path(output).resolve()
    with tempfile.TemporaryDirectory() as home, ThreadingHTTPServer(("127.0.0.1", 0), Provider) as srv:
        # Never inherit user credentials, a remote provider or a real project.
        root = Path(home)
        (root / ".peri").mkdir()
        (root / "work").mkdir()
        (root / "work" / "小王子.md").touch()
        provider = dict(id="local", type="openai", apiKey="test-only",
                        baseUrl=f"http://127.0.0.1:{srv.server_port}/v1")
        profiles = {k: dict(provider="local", model="quest-pty") for k in ("sonnet", "haiku", "opus")}
        config = dict(language="zh-CN", active_alias="sonnet", providers=[provider], profiles=profiles)
        (root / ".peri" / "settings.json").write_text(json.dumps(dict(config=config)))
        env = dict(HOME=home, USERPROFILE=home, PATH=os.environ["PATH"], TMPDIR=home,
                   PERI_QUEST_MODE="1", PERI_QUEST_PTY_LOCAL="1")
        with chdir(root / "work"), patch.dict(os.environ, env, clear=True):
            session = Session(binary, output, width=96, test="terminal_quest_test::queue_pty")
        threading.Thread(target=srv.serve_forever, daemon=True).start()

        def submit(text):
            session.send(b"\x1b[200~" + text.encode() + b"\x1b[201~")
            session.send(b"\r")

        def click(label):
            wait_for_text(session, label)
            session.click(*session.locate(label, scoped=False))

        try:
            session.resize(96, 28)
            wait_for_text(session, "新建 Quest")
            if running:
                submit(books)
                assert started.wait(5)
                submit(lamp)
                wait_for_text(session, "等待中")
                waiting = session.snapshot("03-waiting")
                assert waiting.count(lamp) == 1 and len(received) == 1, waiting
                release.set()
                wait_for_text(session, answers[books])
                partial = session.snapshot("04-stream")
                assert "[rep" not in partial and answers[lamp] not in partial, partial
                finish.set()
                wait_for_text(session, answers[lamp])
                expected = [books, lamp]
                order = [books, answers[books], lamp, answers[lamp]]
                name = "05-steer"
            else:
                submit(first)
                wait_for_text(session, answers[first])
                click("↩ 回复")
                submit(follow)
                wait_for_text(session, answers[follow])
                click("阅读全文")
                wait_for_text(session, "返回列表")
                submit(second)
                wait_for_text(session, answers[second])
                expected = [first, follow, second]
                assert received[0][0] == received[1][0]
                assert f"> Quest: {first}\n> Peri: {answers[first]}" in received[1][2]
                order = [first, follow, answers[follow], second, answers[second]]
                name = "01-idle"
            assert [m[1] for m in received] == expected, received
            assert received[0][0] != received[-1][0]
            session.pump(0.45)
            frame = session.snapshot(name)
            assert "[rep" not in frame and "等待中" not in frame and "[Q" not in frame, frame
            # The composer's provisional title may repeat the first question.
            body = session.body()
            rows = [body.index(part) for part in order]
            assert rows == sorted(rows) and all(body.count(part) == 1 for part in order), frame
            click("Chat")
            last = received[-1][0]
            wait_for_text(session, f"[replay:{last}]")
            raw = session.snapshot("06-chat" if running else "02-chat")
            assert f"[{last}] {expected[-1]}" in raw and answers[expected[-1]] in raw, raw
            click("Quest")
            wait_for_text(session, "已星标")
            back = session.snapshot(name + "-back")
            assert "[rep" not in back and all(part in session.body() for part in order), back
        finally:
            release.set()
            finish.set()
            session.close()
            srv.shutdown()


def main():
    if sys.argv[1:2] == ["--queue"]:
        for running in (False, True):
            queue_pty(sys.argv[2], os.path.join(sys.argv[3], "steer" if running else "idle"), running)
        print("PASS: ACP delivery, quoted follow-up, idle, native tool-boundary steer, Chat switch")
        return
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
