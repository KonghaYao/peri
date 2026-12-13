"""Same-origin NSH Web interactions. Browser speech and OS sharing use explicit test doubles."""
import argparse
import json
import subprocess
from pathlib import Path
from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parents[1]
STUB = """
window.speechInstances = [];
class TestSpeech {
  constructor() { window.speechInstances.push(this); }
  start() { this.started=true; }
  stop() { this.onend(); }
  abort() { this.aborted=true; }
  emit(s) { this.onresult({ results: [[{transcript:s}]] }); }
}
window.SpeechRecognition = TestSpeech;
Object.defineProperty(window.navigator, 'share', {configurable:true,value:async (data)=>{
  window.testShare=data;
}});
"""


def check(browser, url, screens):
    ctx = browser.new_context(viewport={"width": 1365, "height": 1022}, locale="zh-CN")
    ctx.add_init_script(STUB)
    page = ctx.new_page()
    errors = []
    requests = []
    checks = []
    page.set_default_timeout(5000)
    page.on("pageerror", lambda ex: errors.append(str(ex)))
    ctx.on("request", lambda req: requests.append(req.url) if "/api/" in req.url else None)

    def click(name):
        page.get_by_role("button", name=name, exact=True).first.click()

    def textbox(name):
        return page.get_by_role("textbox", name=name, exact=True)

    def shot(name):
        if screens:
            page.wait_for_timeout(160)
            page.screenshot(path=screens/(name + ".png"))

    def ok(name):
        checks.append(name)
        print("✓", name, flush=True)

    try:
        # The web client opens on the welcome card and attaches to its origin
        # automatically. Fail the first info request so the card stays visible.
        page.route("**/api/info", lambda route: route.abort())
        page.goto(url)
        expect(page.get_by_text("连接本机 Peri 后进入真实工作区", exact=False)).to_be_visible()
        expect(page.get_by_role("button", name="重试连接", exact=True)).to_be_visible()
        shot("welcome")
        page.unroute("**/api/info")
        click("重试连接")
        expect(page.get_by_text("还没有项目", exact=False)).to_be_visible(timeout=10000)
        ok("欢迎卡显示连接状态，重试后同源自动连接")
        click("新建项目")
        textbox("项目名称").fill("本地验收")
        click("创建项目")
        expect(page.get_by_role("button", name="分享", exact=True).first).to_be_visible()
        ok("空工作区新建项目后进入项目工作台")
        click("分享")
        # NSH hosts application globals in a same-origin runtime frame.
        app = next(frame for frame in page.frames if frame.url=="about:blank")
        assert app.evaluate("typeof testShare==='undefined'")
        click("系统分享")
        content = app.evaluate("testShare.text")
        assert "本地验收" in content and "dogfood" not in content
        click("关闭")
        ok("系统分享需手动触发，预览排除草稿")
        click("项目聊天")
        textbox("消息").fill("草稿。")
        click("语音输入")
        for width in [390, 840, 1365]:
            page.set_viewport_size({"width": width, "height": 1022})
            close = page.get_by_role("button", name="关闭", exact=True)
            # The close button's right edge is inset by the 12px card padding and a 3px gutter.
            expected = (width + min(476, width - (24 if width < 560 else 48))) / 2 - 15
            expect(close).to_be_visible()
            page.wait_for_function("""right=>[...document.querySelectorAll('[aria-label="关闭"]')].some(
                b=>Math.abs(b.getBoundingClientRect().right-right)<2)""", arg=expected)
        ok("弹窗在手机、平板和宽屏均居中")
        assert app.evaluate("speechInstances.length") == 0
        click("开始中文听写")
        app.evaluate("speechInstances[0].emit('先')")
        app.evaluate("speechInstances[0].emit('先检查。')")
        click("停止听写")
        click("开始中文听写")
        app.evaluate("speechInstances[1].emit('再回复。')")
        app.evaluate("speechInstances[0].emit('过期结果')")
        click("停止听写")
        expect(textbox("听写结果")).to_have_value("先检查。再回复。")
        shot("voice")
        click("插入草稿")
        expect(textbox("消息")).to_have_value("草稿。先检查。再回复。")
        ok("模拟两次听写，忽略迟到的识别回调，确认后才插入")
        click("语音输入")
        click("开始中文听写")
        app.evaluate("speechInstances[2].onerror({error:'not-allowed'})")
        expect(page.get_by_text("语音识别未完成", exact=False)).to_be_visible()
        click("开始中文听写")
        click("关闭")
        app.wait_for_function("speechInstances[3].aborted===true")
        app.evaluate("speechInstances[3].emit('已关闭')")
        expect(textbox("消息")).to_have_value("草稿。先检查。再回复。")
        ok("模拟麦克风权限拒绝与关闭释放")
        page.wait_for_timeout(300)
        click("个人设置")
        click("本地数据")
        shot("local")
        with page.expect_download() as info:
            click("备份当前工作区")
        backup = json.loads(info.value.path().read_text())
        assert any(d["text"] == "草稿。先检查。再回复。" for d in backup["drafts"].values())
        assert "pairing" not in backup and "instance" not in backup
        click("关闭")
        ok("导出 JSON 内容可读且不含连接凭据")
        second = ctx.new_page()
        second.goto(url)
        other = second.get_by_role("textbox", name="消息", exact=True)
        expect(other).to_have_value("草稿。先检查。再回复。")
        other.fill("第二个窗口中的文字")
        expect(page.get_by_text("另一个窗口", exact=False).first).to_be_visible()
        textbox("消息").fill("第一个窗口中的文字")
        page.wait_for_timeout(500)
        shot("conflict")
        second.reload()
        expect(other).to_have_value("第二个窗口中的文字")
        ok("跨窗口收到更新后保护已有保存")
        assert not errors, errors
        assert requests, "同源 web 应当在欢迎卡之后自动连接"
        assert all(url.endswith("/api/info") or url.endswith("/api/list") for url in requests), requests
        ok("全程只读连接信息与会话列表，不调用模型或准备会话")
    finally:
        ctx.close()
    return checks


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--chromium")
    parser.add_argument("--screens", type=Path)
    args = parser.parse_args()
    if args.screens:
        args.screens.mkdir(exist_ok=True, parents=True)
    server = subprocess.Popen(["node", "bridge/server.mjs", "--port", "0"],
                              cwd=ROOT, stdout=subprocess.PIPE, text=True)
    try:
        url = server.stdout.readline().strip().split()[-1]
        assert url.startswith("http://127.0.0.1:")
        with sync_playwright() as pw:
            b = pw.chromium.launch(executable_path=args.chromium,
                                   args=["--disable-dev-shm-usage", "--disable-background-networking"])
            try:
                results = check(b, url, args.screens)
            finally:
                b.close()
    finally:
        server.terminate()
        server.wait(10)
    print(json.dumps({"passed": len(results), "checks": results}, ensure_ascii=False))


if __name__ == "__main__":
    main()
