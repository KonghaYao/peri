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
    wait_for("回复 · ")
    session.send(b"\x1b")
    wait_for("新建 Quest")
    paste(SECOND)
    session.send(b"\r")
    wait_for("首屏绘制时间")
    wait_for("回复 · ")
    assert "Markdown" not in capture("01-prefix")
    click(FIRST)
    control.write_text("next-0")
    wait_for("Markdown")
    frame = capture("02-stream")
    assert "JSONL" not in frame
    assert frame.index(FIRST) < frame.index("Markdown") < frame.index(SECOND)
    control.write_text("next-1")
    wait_for("JSONL")
    click("☆")
    click("↩ 回复")
    paste(FOLLOW)
    frame = capture("03-reply")
    assert "★" in frame and "↪" not in frame and frame.count(FOLLOW) == 1
    session.send(b"\r")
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
    click(FIRST)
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

    def assert_expanded(frame, count):
        assert "灯下十页" not in frame and "阅读全文" not in frame and "返回列表" not in frame, frame
        assert PROMPT in frame, frame
        title = session.display()[session.locate(PROMPT)[1]]
        assert "▾" in title and f"{count} 条回复" in title, frame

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
    assert "给晚上的读书会" in top and PROMPT in top, top
    if quest:
        # The newest task is already open. Its first answer must be visible
        # without a separate reader or any clicks.
        assert_expanded(top, 6)
        assert "周末只做这三件事" in top and "▸" in top, top
    else:
        assert "灯下十页" in top, top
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
            assert_expanded(frame, 6)
        if name == "02-prose":
            assert "浏览器里开着" in frame, frame
        records[name] = body_rows(label, last)
    session.send(b"\x1b[1;5F")
    end = capture("05-end")
    assert "周日验收清单" in end and "撤销合并" in end, end
    if quest:
        assert_expanded(end, 6)
        assert session.locate(PROMPT)[1] == 2, end
        click("☆")
        click("↩ 回复")
    session.send(b"\x1b[200~" + MORE.encode() + b"\x1b[201~")
    draft = capture("06-draft")
    assert draft.count(MORE) == 1, draft
    composer = next(line for line in session.display() if MORE in line)
    assert "❯" in composer, draft
    if quest:
        assert "↪" not in draft and draft.count("周日验收清单") == 1 and "★" in draft, draft
        assert any("回复" in line and PROMPT[:4] in line for line in session.display()[-8:]), draft
    session.send(b"\r")
    wait_for_text(session, "换机前先备份")
    # No jump to the end here. A follow-up must reveal the new answer on its own.
    result = capture("07-answer")
    assert result.index(MORE) < result.index("换机前先备份"), result
    if quest:
        assert_expanded(result, 7)
        click(PROMPT)
        closed = capture("08-folded")
        assert "给晚上的读书会" in closed and PROMPT in closed and "★" in closed, closed
        assert closed.count("▸") == 2 and "↩ 回复" not in closed and "换机前先备份" not in closed, closed
        click(PROMPT)
        reopened = capture("08-reopened")
        assert_expanded(reopened, 7)
        assert "周末只做这三件事" in reopened, reopened
    session.resize(54, 30)
    session.send(b"\x1b[1;5F")
    narrow = capture("09-narrow")
    assert "换机前先备份" in narrow, narrow

    # One tall terminal frame, with no stitching or independently reflowed text.
    session.resize(96, 120)
    full = capture("10-full")
    landmarks = [
        PROMPT, "周末只做这三件事", "一张卡片放得下什么",
        "还有一个容易漏掉的情况", "存成一个 reading.json 文件", "合并重复链接",
        "周日验收清单", MORE, "换机前先备份", "这次迁移就完成了",
    ]
    offsets = [full.index(label) for label in landmarks]
    assert offsets == sorted(offsets) and full.count(MORE) == 1, full
    if quest:
        assert_expanded(full, 7)
        assert full.index("给晚上的读书会") < offsets[0], full
        assert "★" in full, full
    else:
        assert full.index("灯下十页") < offsets[0], full
    records["10-full"] = body_rows(landmarks[1], landmarks[-1])
    # Quest adds one rule after each follow-up; Q2 has five follow-ups here.
    assert len(records["10-full"]) == (100 if quest else 95), full
    return records


def unlabeled_reply_divider(cells):
    glyphs = "".join(cell.data for cell in cells if cell is not None)
    return bool(glyphs) and glyphs[0] == "├" and set(glyphs) <= {"├", "─"}


def compare_long_threads(binary, output):
    results = {}
    for mode in ["chat", "quest"]:
        with tempfile.TemporaryDirectory() as home:
            quest = mode == "quest"
            os.environ.update(HOME=home, USERPROFILE=home, PERI_QUEST_PTY_FIXTURE=mode)
            session = Session(binary, os.path.join(output, mode), width=96, test=LONG_TEST)
            try:
                results[mode] = long_thread(session, quest)
            finally:
                session.close()
    expected_quest_dividers = {"02-prose": 0, "03-table": 0, "04-code": 1, "10-full": 5}
    for key, rows in results["chat"].items():
        other = results["quest"][key]
        i = j = extra_dividers = 0
        while i < len(rows) and j < len(other):
            if rows[i] == other[j]:
                i += 1
                j += 1
            elif unlabeled_reply_divider(other[j]):
                extra_dividers += 1
                j += 1
            else:
                raise AssertionError(
                    (key, i, j, [x for x, (a, b) in enumerate(zip(rows[i], other[j])) if a != b])
                )
        assert i == len(rows), (key, i, len(rows))
        while j < len(other) and unlabeled_reply_divider(other[j]):
            extra_dividers += 1
            j += 1
        assert j == len(other), (key, j, len(other))
        assert extra_dividers == expected_quest_dividers[key], (key, extra_dividers)
        print(f"{key}: {len(rows)} matching Chat rows + {extra_dividers} Quest reply dividers")
    print("PASS: Chat rows match Quest except reply dividers, follow-up, fold, narrow resize, all seven replies in one frame")


def stacked_quests(binary, output):
    """Exercise the single-open accordion, including a long middle task."""
    from wcwidth import wcswidth

    with tempfile.TemporaryDirectory() as home:
        os.environ.update(HOME=home, USERPROFILE=home, PERI_QUEST_PTY_FIXTURE="quest")
        session = Session(binary, output, width=96, test="terminal_quest_test::stacked_quests_pty")
        try:
            def capture(name):
                frame = session.snapshot(name)
                assert session.proc.poll() is None and "模拟数据" in frame, frame
                assert not any(s in frame for s in ("[replay:", "[Q", "阅读全文", "返回列表")), frame
                return frame

            def row(label):
                pos = session.locate(label)
                assert pos is not None, session.snapshot("missing-label")
                return pos[1]

            def select(task, label):
                start = row(task)
                for y, text in enumerate(session.display()[start:], start):
                    if y > start and text.lstrip().startswith(("▾", "▸")):
                        break
                    if label in text:
                        session.click(wcswidth(text[:text.index(label)]), y)
                        return
                raise AssertionError(session.snapshot("missing-action"))

            labels = ["给晚上的读书会", PROMPT, "帮我策划一次旧城散步", "帮我写一条借书提醒", "这批老照片"]
            session.resize(96, 36)
            session.send(b"\x1b[1;5H")
            overview = capture("01-stack")
            assert all(label in overview for label in labels), overview
            assert overview.count("▸") == 4 and "▾" in session.display()[row(labels[-1])], overview
            assert "先保留原片" in overview and "从车站走到河边" not in overview, overview
            select(PROMPT, "☆")
            session.click(*session.locate(labels[2]))
            normal = capture("02-normal")
            assert "从车站走到河边" in normal and "先保留原片" not in normal, normal
            assert "下雨的话也要有备选路线" in normal, normal

            # Capture both ends of the answer and all surrounding headers in
            # a single terminal frame, including the table in the middle.
            session.resize(96, 80)
            full = capture("03-full")
            order = labels[:3] + ["从车站走到河边", "骑楼转角", "雨天改走有顶的街",
                                 "在书店会合", "临走前每人挑一张", "↩ 回复"] + labels[3:]
            offsets = [full.index(s) for s in order]
            assert offsets == sorted(offsets) and full.count("↩ 回复") == 1, full
            display = session.display()
            assert all(display[row(label) - 1].strip() == "" for label in labels[1:]), full
            assert full.count("▾") == 1 and full.count("▸") == 4 and "★" in full, full
            # Only headers and their wrapped continuation use the user surface.
            screen = session.screen.buffer
            surface = screen[row(labels[0])][0].bg
            assert surface != "default"
            for y in [row(s) for s in labels] + [row("下雨的话也要有备选路线")]:
                assert all(screen[y][x].bg == surface for x in range(95)), (y, full)
                assert screen[y][95].bg != surface
            for y in range(row("从车站走到河边"), row("↩ 回复") + 1):
                assert all(screen[y][x].bg == "default" for x in range(95)), (y, full)

            session.resize(96, 36)
            session.send(b"\x1b[1;5H")
            for _ in range(5):
                session.send(b"\x1b[<65;20;10M")
            middle = capture("04-scroll")
            assert row(labels[2]) == 2 and "第二段，沿河往上游走" in middle, middle
            session.send(b"\x1b[1;5F")
            tail = capture("05-end")
            assert row(labels[2]) == 2 and "在书店会合" in tail and labels[-1] in tail, tail
            session.click(*session.locate(labels[3]))
            switched = capture("06-switch")
            assert "还书日是周五" in switched and "在书店会合" not in switched, switched
            assert switched.count("▾") == 1 and "▾" in session.display()[row(labels[3])], switched
            session.click(*session.locate(labels[2]))
            assert "从车站走到河边" in session.body() and "还书日是周五" not in session.body()
            session.send(b"\x1b[1;5F")
            select(labels[2], "↩ 回复")
            follow = "下雨的话，集合点也改一下。"
            session.send(b"\x1b[200~" + follow.encode() + b"\x1b[201~")
            draft = capture("07-draft")
            assert draft.count(follow) == 1 and "↪" not in draft and draft.count("在书店会合") == 1, draft
            composer = next(line for line in session.display() if follow in line)
            assert "❯" in composer, draft
            assert any("回复" in line and labels[2][:4] in line for line in session.display()[-8:]), draft
            session.send(b"\r")
            wait_for_text(session, "把集合点改在站内")
            result = capture("08-follow")
            assert result.index("在书店会合") < result.index(follow) < result.index("把集合点改在站内"), result
            session.resize(54, 34)
            session.send(b"\x1b[1;5H")
            narrow = capture("09-narrow")
            assert labels[2] in narrow and "从车站走到河边" in narrow and "灯下十页" not in narrow, narrow
            # Resizing after a wide, colored title must not leave fragments
            # of its surface behind in a body row or the scrollbar.
            surface = session.screen.buffer[row(labels[0])][0].bg
            assert surface != "default"
            for y in range(1, session.bounds()[1]):
                count = sum(session.screen.buffer[y][x].bg == surface for x in range(54))
                assert count in (0, 53) and session.screen.buffer[y][53].bg != surface, (y, narrow)
            session.send(b"\x1b[1;5F")
            assert "把集合点改在站内" in capture("09-narrow-end")
            session.click(*session.locate(labels[2]))
            session.resize(96, 36)
            folded = capture("10-folded")
            assert all(label in folded for label in labels) and folded.count("▸") == 5, folded
            assert "↩ 回复" not in folded and "把集合点改在站内" not in folded, folded
            session.click(*session.locate("已星标"))
            only = capture("11-starred")
            assert PROMPT in only and "周末只做这三件事" in only and labels[2] not in only, only
            print("PASS: five Quest headers, one full answer, pinned scroll, switch, composer reply, "
                  "narrow resize, collapse and starred filter")
        finally:
            session.close()


def queue_pty(binary, output, running, *, tools=False):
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
    started, release, finish, tool_seen = (threading.Event() for _ in range(4))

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
                if tools:
                    count = sum(m["role"] == "tool" for m in messages)
                    batch = batches.get((question, count))
                    if batch:
                        calls = [dict(index=i, id=f"call_{count + i}", type="function",
                                      function=dict(name=name, arguments=json.dumps(args)))
                                 for i, (name, args) in enumerate(batch)]
                        send({"tool_calls": calls})
                        reason = "tool_calls"
                    else:
                        assert count == (12 if question == shelf else 23)
                        send({"content": f"[replay:{qid}] {answers[question]}"})
                elif question == books:
                    started.set()
                    assert release.wait(15)
                    # A real, read-only tool boundary lets the Host deliver the steer.
                    call = dict(index=0, id="call_books", type="function",
                                function=dict(name="Glob", arguments='{"pattern":"*.md"}'))
                    send({"tool_calls": [call]})
                    reason = "tool_calls"
                elif question == lamp:
                    assert any(m["role"] == "tool" and "小王子" in m["content"] for m in messages)
                    tool_seen.set()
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
        if tools:
            shelf = "看一下书架上的阅读笔记，挑一本适合睡前读的书。"
            garden = "哪些笔记里提到过花园？"
            answers[shelf] = "共 9 本。建议从《小王子》开始，每晚读一章。"
            answers[garden] = "《秘密花园》和《小王子》。"
            names = ["小王子", "秘密花园", "夏洛的网", "银河铁道之夜", "飞鸟集", "山茶文具店",
                     "窗边的小豆豆", "草房子", "城南旧事"]
            paths = [root / "work" / f"{name}.md" for name in names]
            for i, path in enumerate(paths):
                path.write_text(f"# {path.stem}\n" + ("花园里的玫瑰" if i < 2 else "远行"))
            # Send the oldest three as a separate batch so parallel completion
            # order cannot change which calls leave the rolling window.
            batches = {
                (shelf, 0): [("Glob", {"pattern": f"*.{ext}"}) for ext in ("md", "epub", "pdf")],
                (shelf, 3): [("Read", {"file_path": str(path)}) for path in paths],
                (garden, 12): [("Glob", {"pattern": f"*{name}*.md"}) for name in names[:5]]
                              + [("Grep", {"pattern": word, "glob": "*.md"})
                                 for word in ("花园", "玫瑰", "庭院", "鲜花", "花圃", "园丁")],
            }
        else:
            (root / "work" / "小王子.md").touch()
        provider = dict(id="local", type="openai", apiKey="test-only",
                        baseUrl=f"http://127.0.0.1:{srv.server_port}/v1")
        profiles = {k: dict(provider="local", model="quest-pty") for k in ("sonnet", "haiku", "opus")}
        config = dict(language="zh-CN", active_alias="sonnet", providers=[provider],
                      profiles=profiles, betas={"quest-mode": True})
        (root / ".peri" / "settings.json").write_text(json.dumps(dict(config=config)))
        env = dict(HOME=home, USERPROFILE=home, PATH=os.environ["PATH"], TMPDIR=home,
                   PERI_QUEST_PTY_LOCAL="1")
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
            if tools:
                def header(name):
                    frame = session.snapshot(name)
                    rows = session.display()
                    assert "Quest" in rows[0] and "Chat" in rows[0], frame
                    assert rows[1].rstrip() == "", frame
                    assert "工具 · 最近" not in frame and "Tools · last" not in frame, frame
                    return frame

                session.resize(96, 20)
                header("01-empty")
                submit(shelf)
                wait_for_text(session, answers[shelf])
                wait_for_text(session, "回复 · ")
                session.send(b"\x1b")
                wait_for_text(session, "新建 Quest")
                header("01-first")
                submit(garden)
                wait_for_text(session, answers[garden])
                wait_for_text(session, "回复 · ")
                session.pump(0.45)
                header("02-tools")
                assert shelf in session.body() and answers[shelf] not in session.body()
                for active, closed, label in [(shelf, garden, "02-open-first"),
                                              (garden, shelf, "02-open-second")]:
                    click(active)
                    wait_for_text(session, answers[active])
                    header(label)
                    assert closed in session.body() and answers[closed] not in session.body()
                click("☆")
                click("已星标")
                header("03-starred")
                assert shelf in session.body() and garden not in session.body()
                session.resize(96, 28)
                click("Chat")
                wait_for_text(session, f"[replay:{received[-1][0]}]")
                raw = session.snapshot("04-chat")
                assert "工具 · 最近" not in raw and "Glob ×3" in raw and "Grep ×6" in raw, raw
                click("Quest")
                wait_for_text(session, "已星标")
                header("04-quest-back")
                click("全部")
                session.resize(38, 24)
                header("05-narrow")
                return
            if running:
                submit(books)
                wait_for_text(session, "回复 · ")
                assert started.wait(5)
                session.send(b"\x1b")
                wait_for_text(session, "新建 Quest")
                submit(lamp)
                wait_for_text(session, "等待中")
                wait_for_text(session, "回复 · ")
                waiting = session.snapshot("03-waiting")
                assert waiting.count(lamp) == 1 and len(received) == 1, waiting
                release.set()
                assert tool_seen.wait(15)
                click(books)
                wait_for_text(session, answers[books])
                partial = session.snapshot("04-stream")
                assert "[rep" not in partial and answers[lamp] not in partial, partial
                assert session.display()[1].rstrip() == "" and "工具 · 最近" not in partial, partial
                click(lamp)
                finish.set()
                wait_for_text(session, answers[lamp])
                expected = [books, lamp]
                order = [books, lamp, answers[lamp]]
                name = "05-steer"
            else:
                submit(first)
                wait_for_text(session, answers[first])
                # A successful new Quest binds the composer; Esc returns to a
                # normal new-Quest input before staging the second draft.
                wait_for_text(session, "回复 · ")
                session.send(b"\x1b")
                wait_for_text(session, "新建 Quest")
                # Switch an unsent new Quest to a reply and back, using the same editor.
                session.send(b"\x1b[200~" + second.encode() + b"\x1b[201~")
                click("↩ 回复")
                wait_for_text(session, "回复 · ")
                # Esc belongs to an open completion menu before it cancels the reply.
                for prefix, candidate in [(b"/", "/clear"), (b"@md", "小王子.md")]:
                    session.send(prefix)
                    wait_for_text(session, candidate)
                    session.send(b"\x1b")
                    assert not session.locate(candidate, scoped=False)
                    assert session.locate("回复 · ", scoped=False)
                    session.send(b"\x7f" * len(prefix))
                session.send(b"\x1b")
                wait_for_text(session, second)
                click("↩ 回复")
                wait_for_text(session, "回复 · ")
                session.send(b"\x1b[200~" + follow.encode() + b"\x1b[201~")
                draft = session.snapshot("01-reply")
                assert second not in draft and draft.count(follow) == 1 and "↪" not in draft, draft
                click("× 取消")
                restored = session.snapshot("01-cancel")
                assert second in restored and follow not in restored, restored
                click("↩ 继续回复")
                wait_for_text(session, follow)
                session.send(b"\r")
                wait_for_text(session, answers[follow])
                replied = session.snapshot("01-replied")
                parts = [first, answers[first], follow, answers[follow]]
                positions = [replied.index(part) for part in parts]
                assert positions == sorted(positions) and "阅读全文" not in replied, replied
                assert second not in replied and "回复 · " in replied, replied
                click("× 取消")
                wait_for_text(session, second)
                cancelled = session.snapshot("01-replied-cancel")
                assert second in cancelled and "回复 · " not in cancelled, cancelled
                session.send(b"\r")
                wait_for_text(session, answers[second])
                expected = [first, follow, second]
                assert received[0][0] == received[1][0]
                assert f"> Quest: {first}\n> Peri: {answers[first]}" in received[1][2]
                order = [first, second, answers[second]]
                name = "01-idle"
            assert [m[1] for m in received] == expected, received
            assert received[0][0] != received[-1][0]
            session.pump(0.45)
            frame = session.snapshot(name)
            assert "[rep" not in frame and "等待中" not in frame and "[Q" not in frame, frame
            # The composer's provisional title may repeat the first question.
            body = session.body()
            assert answers[expected[0]] not in body, frame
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
    if sys.argv[1:2] == ["--tools"]:
        queue_pty(*sys.argv[2:], running=False, tools=True)
        print("PASS: 23 real tool calls, rolling 20, global filters, Chat and narrow terminal")
        return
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
        os.environ.update(HOME=home, USERPROFILE=home, PERI_QUEST_PTY_FIXTURE="quest")
        session = Session(binary, output, width=88, test=TEST)
        try:
            check(session)
        finally:
            session.close()


if __name__ == "__main__":
    main()
