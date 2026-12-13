"""Measure packaged NSH Web over a real bridge with one synthetic Managed Agents session."""
import argparse
import json
from math import ceil
from pathlib import Path
import subprocess
import time

from playwright.sync_api import expect, sync_playwright

from long_gateway import QUESTION, REPLY, TITLE, label, workbench

ROOT = Path(__file__).resolve().parents[1]

# Read-only measurement. Never inject rows, replace fetch, or call application methods.
WATCH = """
() => {
  const sample = window.historyProbe = {frames: [], tasks: [], inputs: [], last: 0};
  sample.y = el => {
    if (!el.checkVisibility({visibilityProperty:true, opacityProperty:true})) return;
    const box = el.getBoundingClientRect();
    const clip = el.closest('.nsh-scroll')?.getBoundingClientRect();
    if (box.height > 0 && box.top >= (clip?.top ?? 0) - 1 &&
        box.bottom <= (clip?.bottom ?? innerHeight) + 1) return box.top;
  };
  new PerformanceObserver(list => {
    for (const e of list.getEntries()) sample.tasks.push([e.startTime, e.duration]);
  }).observe({type: 'longtask'});
  function tick(t) {
    if (sample.last) sample.frames.push([t, t - sample.last]);
    sample.last = t;
    requestAnimationFrame(tick);
  }
  requestAnimationFrame(tick);
  for (const event of ['pointerdown', 'input']) {
    document.addEventListener(event, () => {
      const at = sample[event] = performance.now();
      if (event === 'input') requestAnimationFrame(() => sample.inputs.push([at, performance.now() - at]));
    }, true);
  }
}
"""

# A mounted offscreen row isn't a successful navigation. Test visible text against its
# scroll viewport as well as the window, and wait another frame for the paint.
IN_VIEW = """
text => {
  for (const el of document.querySelectorAll('span')) {
    if (el.textContent.startsWith(text) && window.historyProbe.y(el) != null) return true;
  }
  return false;
}
"""
SNAPSHOT = r"""
([start, stop, event]) => {
  const {frames, tasks, inputs, y} = window.historyProbe;
  const onset = event ? window.historyProbe[event] : start;
  const during = pairs => pairs.filter(([t]) => t >= onset && t <= stop).map(([,ms]) => ms);
  let mounted = 0;
  const visible = [];
  for (const el of document.querySelectorAll('span')) {
    const m = el.textContent.match(/^记录 (\d+) ·/);
    if (!m) continue;
    mounted++;
    const top = y(el);
    if (top != null) visible.push([top, Number(m[1])]);
  }
  return {
    mounted, visible: visible.sort(([a], [b]) => a-b).map(([,n]) => n),
    elements: document.getElementsByTagName('*').length,
    frames: during(frames), tasks: during(tasks), inputs: during(inputs), onset
  };
}
"""
TICK = "() => new Promise(resolve => requestAnimationFrame(() => resolve(performance.now())))"


def exercise(page, gateway, args, report):
    count = args.messages
    probe = page.context.new_cdp_session(page)
    failures = report["errors"] = []
    phases = report["phases"] = {}
    page.on("pageerror", lambda e: failures.append(str(e)))
    report["load"] = []
    routes = report["routes"] = []

    def response(r):
        if r.status >= 400:
            failures.append(f"{r.status} {r.url}")
        if "/api/" in r.url:
            routes.append(r.url.split("/")[-1])
            if r.status != 200:
                failures.append(f"Bad API response {r.status}")

    page.on("response", response)

    def network(request):
        if request.url.endswith("/api/load"):
            report["load"].append(dict(durationMs=round(request.timing["responseEnd"], 1),
                                       bodyBytes=request.sizes()["responseBodySize"]))

    page.on("requestfinished", network)
    page.set_default_timeout(12000)
    expect.set_options(timeout=12000)

    def button(name):
        return page.get_by_role("button", name=name, exact=True).first

    def field(name):
        return page.get_by_role("textbox", name=name, exact=True).first

    def shot(name):
        page.screenshot(path=args.out / f"{name}.png", animations="disabled")

    def begin():
        return page.evaluate("performance.now()")

    def visible(text):
        page.wait_for_function(IN_VIEW, arg=text, timeout=15000)
        return page.evaluate(TICK)

    def measure(name, start, stop=None, event=None):
        stop = stop or page.evaluate(TICK)
        phase = page.evaluate(SNAPSHOT, [start, stop, event])
        timings = sorted(phase.pop("frames"))
        tasks = phase.pop("tasks")
        onset = phase.pop("onset")
        assert start <= onset < stop, (name, onset, start, stop)
        heap = probe.send("Runtime.getHeapUsage")
        keys = phase.pop("inputs")
        if name == "typing":
            assert len(keys) == len(QUESTION), "Missing keystrokes"
            phase["inputToFrameMs"] = [round(value, 1) for value in keys]
            phase["inputP95Ms"] = round(sorted(keys)[ceil(len(keys) * .95) - 1], 1)
        phase.update(elapsedMs=round(stop - onset, 1), frames=len(timings),
                     frameP95Ms=round(timings[ceil(len(timings) * .95) - 1], 1) if timings else None,
                     frameMaxMs=round(max(timings, default=0), 1), longTasks=len(tasks),
                     longestTaskMs=max(tasks, default=0), jsHeapMiB=round(heap["usedSize"] / 2**20, 1),
                     backingMiB=round(heap.get("backingStorageSize", 0) / 2**20, 1))
        phases[name] = phase
        print(name, json.dumps(phase), flush=True)
        assert not failures, failures
        assert phase["mounted"] < 100, "Message render window exceeded 99 rows"
        rows = phase["visible"]
        assert rows and rows == list(range(rows[0], rows[-1] + 1)), f"Missing or duplicate rows in {name}"

    expect(button(TITLE)).to_be_visible()
    page.evaluate(WATCH)
    start = begin()
    button(TITLE).click()
    stop = visible(label(count))
    measure("open", start, stop, "pointerdown")
    assert len(report["load"]) == 1 and report["load"][0]["bodyBytes"] > 0, "Expected one history response"
    expected = [value for i in range(1, count // 2 + 1) for value in (f"u{i}", f"a{i}")]
    assert gateway.served == expected, "Backend dropped, repeated or reordered messages"
    shot("01-tail")
    page.mouse.move(845, 480)
    start = begin()
    for _ in range(48):
        page.mouse.wheel(0, -220)
        page.wait_for_timeout(16)
    expect(button("回到底部")).to_be_visible()
    page.wait_for_timeout(150)
    measure("scroll", start)
    assert 0 < phases["scroll"]["visible"][-1] < count - 16, "Could not scroll past the initial page"
    shot("02-scroll")
    button("查找当前聊天").click()
    search = field("查找聊天内容")
    expect(search).to_be_visible()
    searches = [("head", "记录 ", 1, count), ("middle", label(count // 2), count // 2, 1),
                ("tail", label(count), count, 1), ("oldest", label(1), 1, 1)]
    for i in range(3):
        for target in (count * 3 // 4, count // 4, count, 1):
            searches.append((f"repeat-{i+1}-{target}", label(target), target, 1))
    for name, term, n, hits in searches:
        start = begin()
        search.fill(term)
        stop = visible(label(n) + " ·")
        measure(name, start, stop, "input")
        assert n in phases[name]["visible"], f"Search missed {n}"
        expect(page.get_by_text("1 / " + str(hits), exact=True)).to_be_visible()
        if name in ("head", "middle"):
            shot("03-head" if name == "head" else "04-middle")
    button("关闭查找").click()
    start = begin()
    button("回到底部").click()
    measure("bottom", start, visible(label(count)), "pointerdown")

    message = field("消息")
    message.focus()
    start = begin()
    for c in QUESTION:
        page.keyboard.insert_text(c)
        page.evaluate(TICK)
    measure("typing", start)
    expect(message).to_have_value(QUESTION)
    expect(button("发送")).to_be_enabled()
    start = begin()
    button("发送").click()
    stop = visible(REPLY)
    expect(button("发送")).to_be_visible()
    measure("stream", start, stop, "pointerdown")
    assert gateway.prompts == [QUESTION]
    shot("05-followup")
    assert not failures, failures
    missing = {"list", "load", "prepare", "send"} - set(routes)
    assert not missing, f"Missing API responses {missing}"
    assert routes.count("send") == 1 and routes.count("load") == 1, "Unexpected duplicate API call"


def main(args):
    args.out.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as pw, workbench(args.root, args.messages) as (url, gateway):
        browser = pw.chromium.launch(executable_path=args.chromium, headless=True,
            args=["--disable-dev-shm-usage", "--lang=zh-CN", "--enable-unsafe-swiftshader"])
        page = browser.new_page(viewport={"width": 1440, "height": 960}, locale="zh-CN")
        report = dict(chromium=browser.version, node=subprocess.check_output(["node", "-v"], text=True).strip(),
                      sessions=1, messages=args.messages, items=len(gateway.items), turns=len(gateway.turns),
                      pages=gateway.pages, result="FAIL")
        start = time.monotonic()
        try:
            page.goto(url)
            exercise(page, gateway, args, report)
            report["result"] = "PASS"
        except Exception as error:
            report["failure"] = str(error)[:350]
            raise
        finally:
            report["seconds"] = round(time.monotonic() - start, 2)
            report["servedMessages"] = len(gateway.served)
            (args.out / "metrics.json").write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
            print(report["result"], report["servedMessages"], "messages", gateway.pages, report.get("errors", []), flush=True)
            browser.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--chromium", help="Local Chromium executable, otherwise Playwright Chromium")
    parser.add_argument("--root", type=Path, default=ROOT, help="Client directory with built Web package and bridge")
    parser.add_argument("--out", type=Path, default=ROOT / ".nsh/long-history")
    parser.add_argument("--messages", type=int, default=12000)
    parser.add_argument("--runs", type=int, choices=range(1, 11), default=1, help="Independent cold runs")
    options = parser.parse_args()
    if not 1000 <= options.messages <= 99998 or options.messages % 2:
        parser.error("Use an even number of messages between 1000 and 99998")
    target = options.out
    for run in range(1, options.runs + 1):
        if options.runs > 1:
            options.out = target / f"run-{run}"
        main(options)
