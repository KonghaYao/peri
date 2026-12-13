"""Dogfood the packaged NSH client. Only the upstream language model is scripted."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import secrets
import socket
import subprocess
import tempfile
import time

from playwright.sync_api import expect, sync_playwright
from model import ASK, EXPAND, FOLLOW_UP, REVIEW, SUMMARY, WRITE, provider

ROOT = Path(__file__).resolve().parents[1]


def ok(message):
    print("PASS", message, flush=True)


def fixture(root, model):
    home = root / "home"
    project = root / "release"
    project.mkdir()
    settings = home / ".peri/settings.json"
    settings.parent.mkdir(parents=True)
    settings.write_text(json.dumps({"config": {
        "active_alias": "sonnet",
        "providers": [{"id": "fixture", "type": "openai", "apiKey": secrets.token_hex(16),
                       "baseUrl": f"http://127.0.0.1:{model.port}/v1"}],
        "profiles": {"sonnet": {"provider": "fixture", "model": "stub-model"}},
    }}))
    env = {key: os.environ[key] for key in ("PATH", "LANG", "LC_ALL", "SHELL") if key in os.environ}
    env.update(HOME=str(home), TMPDIR=str(root), PERI_MINI_DATA=str(root / "mini"),
               NO_PROXY="127.0.0.1,localhost", MISE_OFFLINE="1", MISE_AUTO_INSTALL="0")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    return env, project, port


@contextmanager
def client(env, project, port):
    origin = f"http://127.0.0.1:{port}/"
    root = Path(env["PERI_MINI_DATA"])
    with (project.parent / "bridge.log").open("w+") as log:
        process = subprocess.Popen(["node", "bridge/server.mjs", "--offline", "--cwd", str(project),
                                    "--port", str(port)], cwd=ROOT, env=env, stdout=log, stderr=log)
        try:
            deadline = time.monotonic() + 90
            while origin not in Path(log.name).read_text():
                if process.poll() is not None or time.monotonic() > deadline:
                    raise RuntimeError("Startup failed. Check Mini preflight, offline PGBoxDB and ports 8080/8081. "
                                       + Path(log.name).read_text()[-380:])
                time.sleep(.1)
            assert (root / "supervisor.json").is_file()
            ok("Client started a new managed Mini")
            yield origin
        finally:
            if process.poll() is None:
                process.terminate()
            code = process.wait(105)
            if (root / "supervisor.json").exists():
                raise RuntimeError("Managed Mini did not stop")
            if code:
                raise RuntimeError(f"Client exited with status {code}")
            ok("Client exited, owned Mini supervisor stopped")


def check(browser, screens, backend, model):
    ctx = browser.new_context(viewport={"width": 1440, "height": 960}, locale="zh-CN", timezone_id="Asia/Shanghai")
    page = ctx.new_page()
    page.set_default_timeout(9000)
    expect.set_options(timeout=12000)
    errors, routes = [], []
    page.on("pageerror", lambda e: errors.append(str(e)))

    def response(r):
        if "/api/" in r.url:
            routes.append((r.url.split("/")[-1], r.status))

    page.on("response", response)

    def button(name):
        return page.get_by_role("button", name=name, exact=isinstance(name, str)).first

    def field(name):
        return page.get_by_role("textbox", name=name, exact=True).first

    def shot(name):
        page.wait_for_timeout(350)
        page.screenshot(path=screens / (name + ".png"), animations="disabled")

    def send(text):
        field("消息").fill(text)
        expect(button("发送")).to_be_enabled()
        button("发送").click()

    def done(value):
        expect(page.get_by_text(value, exact=False).last).to_be_visible(timeout=25000)
        expect(button("发送")).to_be_visible()

    try:
        with client(*backend) as url:
            page.goto(url)
            expect(field("消息")).to_be_visible()
            expect(page.get_by_text("本机托管")).to_be_visible()
            shot("01-home")
            page.set_viewport_size({"width": 840, "height": 768})
            expect(button("收起侧栏")).to_be_visible()
            page.set_viewport_size({"width": 839, "height": 768})
            expect(button("打开侧栏")).to_be_visible()
            page.set_viewport_size({"width": 1440, "height": 960})
            expect(button("收起侧栏")).to_be_visible()
            ok("Fresh workspace opened through same-origin pairing")
            field("消息").fill("/help")
            button("/help").click()
            expect(page.get_by_role("dialog", name="快捷键与帮助")).to_be_visible()
            page.keyboard.press("Escape")
            expect(page.get_by_role("dialog")).to_have_count(0)
            ok("Slash commands and keyboard dismissal")
            send(WRITE)
            done("核对完成")
            assert model.read and model.calls[:2] == ["Write", "Read"], model.calls
            expect(page.get_by_role("button", name=re.compile("^工具 "))).to_have_count(2)
            shot("02-chat")
            ok("Write and Read ran in Mini, model confirmed the file content")
            details = button(re.compile("^工具 "))
            details.click()
            expect(button("复制调用参数")).to_be_visible()
            shot("02b-details")
            details.click()
            button("会话工具").click()
            expect(page.get_by_text("已调用", exact=True).first).to_be_visible()
            button("关闭").click()
            ok("Inspected tool arguments and session tools")
            send(ASK)
            expect(button("提交回答")).to_be_disabled()
            page.reload()
            button(WRITE).click()
            expect(button("提交回答")).to_be_disabled()
            assert ("resume", 200) in routes and model.calls.count("AskUserQuestion") == 1
            ok("Reattached to a live question after reload without resubmission")
            for choice in ["小范围试用", "登录流程", "文件同步"]:
                button(choice).click()
            shot("03-choices")
            button("提交回答").click()
            done("收到选择")
            assert model.answered
            ok("Single and multiple selections reached the model")
            send(EXPAND)
            expect(page.get_by_text("正在展开检查项", exact=False).last).to_be_visible()
            field("消息").fill(SUMMARY)
            button("加入队列").click()
            expect(button("取回待发")).to_be_visible()
            shot("04-stream")
            # The stream can finish before the separate cancel POST resolves.
            # Wait for both, regardless of which the browser receives first.
            with page.expect_response(lambda r: r.url.endswith("/api/cancel")) as cancel:
                button("停止生成").click()
            assert cancel.value.status == 200
            expect(button("发送")).to_be_visible()
            expect(page.get_by_text("已停止", exact=False).last).to_be_visible()
            expect(button("取回待发")).to_be_visible()
            assert routes.count(("send", 200)) == 3
            ok("Cancelled generation, verified no automatic delivery on stop")
            button("取回待发").click()
            expect(field("消息")).to_have_value(SUMMARY)
            button("发送").click()
            done("发布摘要")
            button("查找当前聊天").click()
            with page.expect_response(lambda r: r.url.endswith("/api/search")) as search:
                field("查找聊天内容").fill("核对完成")
            assert search.value.status == 200 and search.value.json()["total"] == 1
            expect(page.get_by_text("1 / 1", exact=True)).to_be_visible()
            assert not any(route == "export" for route, _ in routes)
            shot("05-find")
            button("关闭查找").click()
            ok("Sent a follow-up and searched the current conversation")
        with client(*backend) as url:
            page.goto(url)
            expect(button(WRITE)).to_be_visible()
            button(WRITE).click()
            done("发布摘要")
            assert ("load", 200) in routes
            ok("Session and transcript survived a complete client and Mini restart")
            page.set_viewport_size({"width": 390, "height": 844})
            expect(button("打开侧栏")).to_be_visible()
            shot("06-mobile")
            button("打开侧栏").click()
            expect(button("收起侧栏")).to_be_visible()
            shot("06b-drawer")
            button("收起侧栏").click()
            ok("Narrow layout and navigation drawer")
            page.set_viewport_size({"width": 1440, "height": 960})
            button("返回项目").click()
            from drag import exercise_drag
            exercise_drag(page, shot)
            ok("Project and session drag, resize and reload")
            button("添加附件").click()
            button("粘贴文字").click()
            field("名称").fill("发布节奏")
            field("正文").fill("周三进行小范围试用，周五回访。")
            button("保存来源").click()
            button("发布节奏").click()
            field("消息").fill("@发布")
            button("发布节奏").click()
            field("消息").fill("请核对这份发布节奏。")
            page.wait_for_timeout(400)
            page.reload()
            expect(field("消息")).to_have_value("请核对这份发布节奏。")
            expect(button("发布节奏")).to_be_visible()
            shot("09-sources")
            button("发送").click()
            done("已核对发布节奏")
            assert model.referenced
            ok("Explicit @ reference and draft survived reload and reached provider")
            send(REVIEW)
            expect(page.get_by_text("回访计划已准备好", exact=False).last).to_be_visible()
            field("消息").fill(FOLLOW_UP)
            button("加入队列").click()
            expect(page.get_by_text("本轮完成后发送", exact=True)).to_be_visible()
            field("消息").fill("稍后再补充其他意见")
            model.review.set()
            done("回访问题清单")
            assert model.follow_ups == 1
            expect(field("消息")).to_have_value("稍后再补充其他意见")
            shot("10-queue")
            ok("Successful end delivered the queued message once and preserved new input")
            assert not errors, errors
            assert all(status == 200 for _, status in routes), routes
            ok("No page exceptions or failed API responses")
    except Exception:
        shot("failure")
        print("Recent API responses", routes[-15:], "model tools", model.calls, "page errors", errors, flush=True)
        print(page.locator("body").aria_snapshot()[-1800:], flush=True)
        raise
    finally:
        ctx.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--chromium", help="Local Chromium executable, defaults to Playwright Chromium")
    parser.add_argument("--screens", type=Path, default=ROOT / ".nsh/dogfood")
    args = parser.parse_args()
    args.screens.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="nsh-") as path, provider() as model, sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=args.chromium, headless=True,
            args=["--disable-dev-shm-usage", "--lang=zh-CN", "--enable-unsafe-swiftshader"])
        print("NSH Web • Chromium", browser.version, "• deterministic loopback model", flush=True)
        try:
            check(browser, args.screens, fixture(Path(path), model), model)
        finally:
            browser.close()
