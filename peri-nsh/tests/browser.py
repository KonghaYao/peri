"""Interactive browser acceptance against a private Peri process and a local model."""
import argparse
import base64
import json
import os
from pathlib import Path
import re
import subprocess
from time import monotonic
from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parents[1]
PNG = base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--screens", type=Path)
    parser.add_argument("--chromium")
    args = parser.parse_args()
    if not os.environ.get("PERI_NSH_TEST_BIN"):
        parser.error("Set PERI_NSH_TEST_BIN to the absolute path to a trusted Peri binary.")
    if args.screens:
        args.screens.mkdir(parents=True, exist_ok=True)
    started = monotonic()
    server = subprocess.Popen(["node", "tests/live/serve.mjs", "--port", "0"], cwd=ROOT,
                              stdout=subprocess.PIPE, text=True)
    try:
        url = server.stdout.readline().strip().split()[-1]
        assert url.startswith("http://127.0.0.1:")
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(executable_path=args.chromium,
                args=["--disable-dev-shm-usage", "--disable-background-networking"])
            try:
                checks = check(browser, url, args.screens)
            finally:
                browser.close()
    finally:
        server.terminate()
        server.wait(timeout=12)
    print(json.dumps({"passed": len(checks), "checks": checks, "seconds": round(monotonic()-started, 1)}, ensure_ascii=False))


def check(browser, url, screens):
    checks = []
    errors = []
    requests = []
    context = browser.new_context(viewport={"width": 1365, "height": 1022}, device_scale_factor=1.5, locale="zh-CN")
    page = context.new_page()
    page.set_default_timeout(9000)
    page.on("pageerror", lambda err: errors.append(str(err)))
    page.on("request", lambda r: requests.append((r.url.split("/")[-1], r.post_data_json))
            if "/api/" in r.url and r.method == "POST" else None)

    def shot(label):
        if screens:
            page.wait_for_timeout(180)
            page.screenshot(path=screens / (label + ".png"))

    def done(label):
        checks.append(label)
        print("✓", label, flush=True)

    def btn(name):
        return page.get_by_role("button", name=name, exact=True).first

    def click(name):
        btn(name).click()

    def text(part):
        return page.get_by_text(part, exact=False).last

    def message(value):
        area = page.get_by_role("textbox",name="消息",exact=True)
        area.fill(value)
        area.press("Enter")

    def idle():
        expect(btn("发送")).to_be_visible(timeout=15000)

    def last(which):
        return next(body for method, body in reversed(requests) if method == which)

    try:
        page.goto(url)
        expect(btn("项目来源")).to_be_visible()
        shot("home")
        assert not requests
        done("演示模式打开时不会连接 ACP")
        click("项目来源")
        click("Native Shell")
        click("在当前消息中引用")
        expect(btn("Native Shell")).to_be_visible()
        click("Native Shell")
        expect(btn("Native Shell")).to_have_count(0)
        done("从项目加入来源并移除")
        click("编辑消息")
        field = page.get_by_role("textbox",name="消息",exact=True)
        field.fill("待复核 https://nsh.dev/ 的交互")
        field.press("Shift+Enter")
        assert field.input_value().endswith("\n")
        page.wait_for_timeout(400)
        page.reload()
        expect(text("待复核")).to_be_visible()
        done("多行草稿跨刷新保留")
        click("分享")
        with page.expect_download() as event:
            click("导出 Markdown")
        artifact = event.value.path().read_text()
        assert "SuperAgent" in artifact and "待复核" not in artifact
        click("关闭")
        done("导出项目摘要排除草稿")
        page.keyboard.press("Control+k")
        page.get_by_role("textbox", name="搜索内容", exact=True).fill("H01")
        shot("search")
        page.keyboard.press("Escape")
        expect(btn("关闭")).to_have_count(0)
        done("快捷键和搜索")
        page.set_viewport_size({"width": 390, "height": 844})
        expect(btn("打开侧栏")).to_be_visible()
        shot("narrow")
        click("打开侧栏")
        click("新聊天")
        expect(field).to_be_visible()
        page.set_viewport_size({"width": 1365, "height": 1022})
        done("宽窄窗口往返、侧栏和输入框")
        click("Peri 连接")
        click("连接本机 Peri")
        expect(text("本地 · ACP")).to_be_visible()
        assert last("info") == {}
        done("连接真实 Peri 的隔离工作区")
        click("选择模型")
        expect(text("opus")).to_be_visible()
        shot("model")
        click("确定")
        click("插件")
        click("sample")
        shot("plugin")
        click("完成 · 已选 1 个插件")
        prepared = [r for m,r in requests if m == "prepare"]
        assert prepared[0] == {} and prepared[1]["sessionId"]
        done("模型和插件复用同一预备会话")
        click("添加附件")
        with page.expect_file_chooser() as picker:
            click("上传文件或图片")
        picker.value.set_files([{"name":"pixel.png","mimeType":"image/png","buffer":PNG},
                                {"name":"readme.txt","mimeType":"text/plain","buffer":"试验文字".encode()}])
        expect(btn("pixel.png")).to_be_visible()
        expect(btn("readme.txt")).to_be_visible()
        first = "请检查这份资料和插件。"
        message(first)
        expect(text("1 张图片")).to_be_visible()
        idle()
        assert "试验文字" in last("send")["text"]
        assert "sample@market" in last("send")["pluginIds"]
        assert "model" not in last("send") and "effort" not in last("send")
        initial = last("send")["sessionId"]
        shot("message")
        done("图片、文本和插件进入模型请求")
        message("审批演练")
        expect(btn("拒绝本次请求")).to_be_visible()
        shot("permission")
        click("拒绝本次请求")
        expect(text("文件未写入")).to_be_visible()
        idle()
        assert last("permission")["optionId"] is None
        done("拒绝临时目录写入")
        message("审批演练")
        expect(btn("拒绝本次请求")).to_be_visible()
        page.get_by_text(re.compile(r"^(Allow once|仅允许这一次|本次允许)$")).first.click()
        expect(text("已在临时工作区写入")).to_be_visible()
        idle()
        assert last("permission")["optionId"] == "allow_once"
        done("明确允许单次写入")
        message("停止演练")
        expect(text("可以随时停止")).to_be_visible()
        shot("stream")
        click("停止生成")
        idle()
        expect(text("已停止")).to_be_visible()
        message("继续这个话题")
        expect(text("第 6 次模型请求")).to_be_visible()
        idle()
        assert initial == last("send")["sessionId"]
        done("中止生成、原会话续聊")
        click("新聊天")
        message("第二个会话")
        expect(text("已收到第 1 次模型请求")).to_be_visible()
        idle()
        assert initial != last("send")["sessionId"]
        click("更多")
        click("Peri 会话")
        with page.expect_response("**/api/list"):
            click("刷新 Peri 会话")
        shot("history")
        click("关闭")
        click(first)
        message("重回旧话题")
        expect(btn("创建分支并继续")).to_be_visible()
        shot("fork")
        assert last("send")["text"] == "第二个会话"
        click("创建分支并继续")
        expect(text("第 7 次模型请求")).to_be_visible(timeout=15000)
        idle()
        assert last("send")["sessionId"] != initial
        assert last("prepare").get("allowFork") is True
        shot("resumed")
        done("明确确认后创建历史分支并继承上下文")
        click("插件")
        expect(btn("sample")).to_be_visible()
        click("管理已安装插件")
        click("sample · 用户")
        shot("plugin-confirm")
        click("保持不变")
        assert not any(m=="configurePlugin" for m,_ in requests)
        click("sample · 用户")
        click("确认停用")
        expect(text("重载后停用")).to_be_visible()
        assert last("configurePlugin")["enabled"] is False
        assert last("configurePlugin")["sessionId"] == last("send")["sessionId"]
        shot("plugin-saved")
        click("sample · 用户")
        click("确认启用")
        expect(text("将在重新加载后启用")).to_be_visible()
        assert last("configurePlugin")["enabled"] is True
        click("关闭")
        done("隔离 HOME 中确认停用插件、撤销并恢复原设置")
        assert not errors, errors
        done("浏览器没有未处理的页面异常")
    except BaseException:
        shot("failure")
        print(page.locator("body").inner_text()[-480:])
        raise
    finally:
        context.close()
    return checks


if __name__ == "__main__":
    main()
