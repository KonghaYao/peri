"""Regression test for retained memory during navigation in packaged NSH Web.

Run after `nsh package --target web`. Uses a loopback gateway, the production
Node bridge, and Chromium CDP counters. No heap snapshots or message bodies
are written. Run long_history.py separately for latency and scrolling.
"""
import argparse
import json
from pathlib import Path

from playwright.sync_api import expect, sync_playwright

from long_gateway import TITLE, label, workbench
from long_history import collect_garbage

ROOT = Path(__file__).resolve().parents[2]
COUNT = 12_000
WARMUP = 32
REOPENS = 8
IN_VIEW = """
text => [...document.querySelectorAll('span')].some(el => {
  if (!el.textContent.startsWith(text)) return false;
  const rect = el.getBoundingClientRect();
  const clip = el.closest('.nsh-scroll')?.getBoundingClientRect();
  return rect.height > 0 && rect.top >= (clip?.top ?? 0) - 1 &&
    rect.bottom <= (clip?.bottom ?? innerHeight) + 1;
})
"""
# Compare like-for-like views after warming layout, Markdown and search.
# The WebAssembly arena can grow without shrinking when its contents are freed.
# Count its backing separately so a flat JS heap cannot hide large regressions.
GROWTH = dict(jsMiB=2.5, backingMiB=5, elements=100, nodes=160, jsEventListeners=80)


def exercise(page, jumps, report):
    samples = report["samples"]
    cdp = page.context.new_cdp_session(page)
    cdp.send("HeapProfiler.enable")
    page.set_default_timeout(15_000)
    page.on("pageerror", lambda error: report["errors"].append(str(error)))

    def button(name):
        return page.get_by_role("button", name=name, exact=True).first

    def visible(target):
        page.wait_for_function(IN_VIEW, arg=label(target) + " ·").dispose()
        page.evaluate("() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => r())))")

    def sample(phase):
        collect_garbage(page, cdp)
        usage = cdp.send("Runtime.getHeapUsage")
        samples[phase] = dict(jsMiB=round(usage["usedSize"] / 2**20, 3),
                              backingMiB=round(usage["backingStorageSize"] / 2**20, 3),
                              elements=page.locator("*").count(), **cdp.send("Memory.getDOMCounters"))
        print(phase, samples[phase], flush=True)

    def visit():
        button(TITLE).click()
        visible(COUNT)

    def leave():
        button("返回项目").click()
        expect(button("查找当前聊天")).to_have_count(0)
        # The workspace may keep empty cells ready for reuse. Its hidden
        # nodes must not expose the previous conversation's text.
        expect(page.locator("span").filter(has_text="记录 ")).to_have_count(0)

    def search(target, action=None):
        with page.expect_response("**/api/search") as event:
            if action:
                button(action).click()
            else:
                field.fill(label(target) if target else "记录 ")
        response = event.value
        assert response.ok, response.status
        body = response.json()
        assert body["total"] == (COUNT if action or target is None else 1)
        assert 0 <= body["focus"] < len(body["messages"]) <= 64
        assert body["messages"][body["focus"]]["text"].startswith(label(target or 1) + " ·")
        visible(target or 1)
        report["responses"] += 1

    def batch(repeat):
        button("查找当前聊天").click()
        # Replacing the query exercises debouncing and direct page changes.
        for _ in range(repeat):
            for target in (9_000, 3_000, 1, COUNT):
                search(target)
        # Keep the input untouched while wrapping previous/next between the
        # two ends of the same conversation. The setup query is uncounted.
        search(None)
        for _ in range(2 * repeat):
            search(COUNT, "上一个结果")
            search(1, "下一个结果")
        # Drop the search field's native undo history before comparing DOM.
        button("关闭查找").click()
        button("回到底部").click()
        visible(COUNT)

    field = page.get_by_role("textbox", name="查找聊天内容", exact=True).first
    visit()
    batch(WARMUP // 8)
    sample("warm")
    for group in range(1, 5):
        batch(jumps // 32)
        sample(f"jump-{group * jumps // 4}")
    page.wait_for_timeout(3_000)
    sample("idle")
    leave()
    sample("closed")
    for _ in range(REOPENS):
        visit()
        leave()
    # Match the idle period after the series of jumps. Rapid remounts
    # otherwise leave a transient backlog of native finalizers.
    page.wait_for_timeout(3_000)
    sample("closed-again")
    cdp.detach()

    def compare(start, end, limits):
        delta = {key: round(samples[end][key] - samples[start][key], 3) for key in limits}
        report["growth"][end] = delta
        for key, budget in limits.items():
            if delta[key] > budget:
                report["errors"].append(f"{start} to {end}: {key} grew by {delta[key]}, limit {budget}")

    compare("warm", "idle", GROWTH)
    compare("closed", "closed-again", {**GROWTH, "elements": 8, "nodes": 32, "jsEventListeners": 16})
    assert not report["errors"], report["errors"]


def main(args):
    args.out.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as pw, workbench(args.root, COUNT) as (open_ui, _):
        browser = pw.chromium.launch(executable_path=args.chromium, headless=True,
            args=["--disable-dev-shm-usage", "--lang=zh-CN", "--enable-unsafe-swiftshader"])
        page = browser.new_page(viewport={"width": 1440, "height": 960}, locale="zh-CN")
        report = dict(chromium=browser.version, messages=COUNT, warmupJumps=WARMUP, jumps=args.jumps,
                      reopens=REOPENS, responses=0, samples={}, growth={}, errors=[], result="FAIL")
        try:
            open_ui(page)
            exercise(page, args.jumps, report)
            report["result"] = "PASS"
        finally:
            (args.out / "heap.json").write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
            browser.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--chromium", help="Local executable, defaults to Playwright Chromium")
    parser.add_argument("--root", type=Path, default=ROOT, help="Client directory with built Web package and bridge")
    parser.add_argument("--out", type=Path, default=ROOT / ".nsh/heap-history")
    parser.add_argument("--jumps", type=int, default=256, help="Measured jumps, in multiples of 32")
    options = parser.parse_args()
    if options.jumps < 32 or options.jumps % 32:
        parser.error("Use a positive multiple of 32 for --jumps")
    main(options)
