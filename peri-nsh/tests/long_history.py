"""Measure packaged NSH Web over a real bridge with one synthetic Managed Agents session."""
import argparse
import json
from math import ceil
from pathlib import Path
import re
import subprocess
import time

from playwright.sync_api import expect, sync_playwright

from long_gateway import QUESTION, REPLY, TITLE, label, workbench

ROOT = Path(__file__).resolve().parents[1]

# Read-only measurement. Never inject rows, replace fetch, or call application methods.
WATCH = r"""
() => {
  const sample = window.historyProbe = {frames: [], tasks: [], inputs: [], last: 0};
  sample.y = el => {
    if (!el.checkVisibility({visibilityProperty:true, opacityProperty:true})) return;
    const box = el.getBoundingClientRect();
    const clip = el.closest('.nsh-scroll')?.getBoundingClientRect();
    if (box.height > 0 && box.top >= (clip?.top ?? 0) - 1 &&
        box.bottom <= (clip?.bottom ?? innerHeight) + 1) return box.top;
  };
  sample.rows = () => {
    let mounted = 0;
    const visible = [];
    for (const el of document.querySelectorAll('span')) {
      const m = el.textContent.match(/^记录 (\d+) ·/);
      if (!m) continue;
      mounted++;
      const top = sample.y(el);
      if (top != null) visible.push([top, Number(m[1])]);
    }
    return {mounted, visible: visible.sort(([a], [b]) => a-b).map(([,n]) => n)};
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
  const {frames, tasks, inputs, rows} = window.historyProbe;
  const onset = event ? window.historyProbe[event] : start;
  const during = pairs => pairs.filter(([t]) => t >= onset && t <= stop).map(([,ms]) => ms);
  return {
    ...rows(),
    elements: document.getElementsByTagName('*').length,
    frames: during(frames), tasks: during(tasks), inputs: during(inputs), onset
  };
}
"""
TICK = "() => new Promise(resolve => requestAnimationFrame(() => resolve(performance.now())))"


def collect_garbage(page, cdp):
    # NSH releases references across the JS/Wasm boundary in stages. Let
    # deferred cleanup and finalizer tasks run between Chromium collections.
    page.wait_for_timeout(450)
    for _ in range(3):
        cdp.send("HeapProfiler.collectGarbage")
        page.wait_for_timeout(120)
    cdp.send("HeapProfiler.collectGarbage")


def history_response(request, count):
    """Read responses after marking paint, keeping only bounded metrics and row numbers."""
    response = request.response()
    body = response.json()
    params = request.post_data_json
    stats = dict(durationMs=round(request.timing["responseEnd"], 1),
                 bodyBytes=request.sizes()["responseBodySize"], cursor="cursor" in params,
                 older=bool(body.get("older")), newer=bool(body.get("newer")))
    assert body["sessionId"] == params["sessionId"]
    assert 0 < stats["bodyBytes"] < 96 * 1024, "Unbounded history payload"
    rows = []
    for message in body["messages"]:
        match = re.match(r"^记录 (\d+) ·", message["text"])
        assert match, "Unnumbered row in history"
        rows.append(int(match[1]))
    assert len(rows) <= 64, f"Expected a single page, got {len(rows)} rows"
    stats.update(rows=len(rows))
    if rows:
        assert rows == list(range(rows[0], rows[-1] + 1)), "Gap, duplicate or reversed message"
        assert 1 <= rows[0] <= rows[-1] <= count
        stats.update(first=rows[0], last=rows[-1])
    if request.url.endswith("/search"):
        stats.update(query=params["query"].strip(), index=body["index"], total=body["total"])
        focus = body["focus"]
        if stats["total"]:
            assert 0 <= focus < len(rows)
            stats["target"] = rows[focus]
        else:
            assert not rows and focus == -1
    else:
        assert rows
    return stats


def exercise(page, gateway, args, report, open_ui):
    count = args.messages
    probe = page.context.new_cdp_session(page)
    failures = report["errors"] = []
    phases = report["phases"] = {}
    page.on("pageerror", lambda e: failures.append(str(e)))
    loads = report["load"] = []
    results = report["search"] = []
    pending = []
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
        if request.url.endswith(("/api/load", "/api/search")):
            pending.append(request)

    def inspect_pages():
        while pending:
            request = pending.pop(0)
            report[request.url.split("/")[-1]].append(history_response(request, count))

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
        page.wait_for_function(IN_VIEW, arg=text, timeout=30000).dispose()
        return page.evaluate(TICK)

    def settled_memory():
        # Drop the probe's own samples outside timed interactions.
        page.evaluate("""() => {
            const p = window.historyProbe;
            p.frames.length = p.tasks.length = p.inputs.length = 0;
        }""")
        collect_garbage(page, probe)
        heap = probe.send("Runtime.getHeapUsage")
        return dict(jsHeapBytes=heap["usedSize"], backingBytes=heap.get("backingStorageSize"),
                    **probe.send("Memory.getDOMCounters"))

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
        inspect_pages()
        assert phase["mounted"] < 100, "Message render window exceeded 99 rows"
        rows = phase["visible"]
        assert rows and rows == list(range(rows[0], rows[-1] + 1)), f"Missing or duplicate rows in {name}"

    open_ui(page)
    expect(button(TITLE)).to_be_visible()
    assert not gateway.reads, "Opening the session list fetched message history"
    page.evaluate(WATCH)
    start = begin()
    button(TITLE).click()
    stop = visible(label(count))
    measure("open", start, stop, "pointerdown")
    shot("01-tail")
    send = button("发送").bounding_box()
    assert send and send["y"] > page.viewport_size["height"] * .8, "Composer detached from bottom"
    page.wait_for_timeout(250)
    inspect_pages()
    reads = gateway.reads.copy()
    report["openBackend"] = dict(requests=reads, messages=len(gateway.served))
    assert len(loads) == 1 and not results and "export" not in routes, "Expected a single initial page"
    tail = loads[0]
    assert not tail["cursor"] and tail["older"] and not tail["newer"] and tail["last"] == count
    assert sorted((r["kind"], r.get("order")) for r in reads) == [
        ("items", "desc"), ("turns", "desc"),
    ], "Expected one descending page of items and turn metadata"
    assert sum(r["count"] for r in reads) <= 129, "Initial upstream sweep"

    def scroll(name, direction):
        page.mouse.move(845, 480)
        start = begin()
        for _ in range(48):
            page.mouse.wheel(0, direction * 220)
            page.wait_for_timeout(16)
        expect(button("回到底部")).to_be_visible()
        page.wait_for_timeout(150)
        measure(name, start)

    scroll("scroll", -1)
    assert phases["scroll"]["visible"][0] < tail["first"], "Could not scroll past the initial page"
    shot("02-scroll")

    # Cross two whole three-page windows, then reverse to the newest page.
    # Check response order and sample the actual viewport at each boundary.
    window = 3
    pages = 2 * window + 1

    def roll(name, direction):
        start, before = begin(), len(loads)
        crossed = set()
        for _ in range(300):
            page.mouse.wheel(0, direction * 320)
            page.wait_for_timeout(16)
            inspect_pages()
            rows = page.evaluate("window.historyProbe.rows().visible")
            assert rows and rows == list(range(rows[0], rows[-1] + 1)), (name, rows)
            crossed.update(rows[:-1])
            if direction < 0 and len(loads) >= pages and rows[-1] <= loads[-1]["last"]:
                break
            if direction > 0 and rows[-1] == count:
                break
        page.wait_for_timeout(200)
        measure(name, start)
        seams = [r["last"] if direction < 0 else r["first"] - 1 for r in loads[before:]]
        phases[name]["crossedAfter"] = seams
        assert seams and crossed.issuperset(seams), (name, set(seams) - crossed)

    roll("older", -1)
    assert len(loads) >= pages and phases["older"]["visible"][0] < loads[-2]["first"]
    for newer, older in zip(loads, loads[1:]):
        assert older["cursor"] and older["last"] + 1 == newer["first"], "Broken older-page boundary"
    def check_forward(base, pages):
        assert pages, "Expected a newer page"
        for newer in pages:
            assert newer["cursor"] and newer["first"] == base["last"] + 1, "Broken newer-page boundary"
            base = newer

    before = len(loads)
    roll("newer", 1)
    assert count in phases["newer"]["visible"]
    assert len(loads) - before >= pages - window, "Missing newer pages after eviction"
    check_forward(loads[before - window], loads[before:])
    assert "search" not in routes and len(gateway.served) < count, "History prefetched in full"

    report["retainedBeforeSearch"] = settled_memory()
    button("查找当前聊天").click()
    search = field("查找聊天内容")
    expect(search).to_be_visible()

    def find(name, term, target, hits=1, index=0, action=None):
        before = len(results)
        start = begin()
        if action:
            button(action).click()
        else:
            search.fill(term)
        stop = visible(label(target) + " ·")
        measure(name, start, stop, "pointerdown" if action else "input")
        assert target in phases[name]["visible"], f"Search missed {target}"
        expect(page.get_by_text(f"{index + 1} / {hits}", exact=True)).to_be_visible()
        assert len(results) == before + 1, "Expected one backend search per navigation"
        result = results[-1]
        assert result["query"] == term.strip() and result["total"] == hits
        assert result["index"] == index and result["target"] == target
        return result

    find("head", "记录 ", 1, count)
    shot("03-head")
    find("previous", "记录 ", count, count, count - 1, "上一个结果")
    find("next", "记录 ", 1, count, 0, "下一个结果")
    middle = find("middle", label(count // 2), count // 2)
    assert middle["older"] and middle["newer"], "Missing bidirectional search context"
    shot("04-middle")
    before = len(loads)
    scroll("from-search", 1)
    check_forward(middle, loads[before:])
    assert phases["from-search"]["visible"][-1] > middle["last"]
    find("tail", label(count), count)
    find("oldest", label(1), 1)
    tool = count // 40 * 10
    find("tool", f"反馈单 {tool} · 工具回读", tool * 2)
    for i in range(3):
        for target in (count * 3 // 4, count // 4, count, 1):
            find(f"repeat-{i+1}-{target}", label(target), target)
    search.fill("这条记录不存在")
    expect(page.get_by_text("无结果", exact=True)).to_be_visible()
    inspect_pages()
    assert results[-1]["total"] == 0 and results[-1]["query"] == "这条记录不存在"
    button("关闭查找").click()
    start = begin()
    button("回到底部").click()
    measure("bottom", start, visible(label(count)), "pointerdown")
    report["retainedAfterSearch"] = settled_memory()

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
    missing = {"list", "load", "search", "prepare", "send"} - set(routes)
    assert not missing, f"Missing API responses {missing}"
    assert routes.count("send") == 1 and routes.count("search") == len(results)
    assert routes.count("load") == len(loads) and "export" not in routes
    probe.detach()


def main(args):
    args.out.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as pw, workbench(args.root, args.messages) as (open_ui, gateway):
        browser = pw.chromium.launch(executable_path=args.chromium, headless=True,
            args=["--disable-dev-shm-usage", "--lang=zh-CN", "--enable-unsafe-swiftshader"])
        page = browser.new_page(viewport={"width": 1440, "height": 960}, locale="zh-CN")
        report = dict(chromium=browser.version, node=subprocess.check_output(["node", "-v"], text=True).strip(),
                      sessions=1, messages=args.messages, items=len(gateway.items), turns=len(gateway.turns),
                      pages=gateway.pages, result="FAIL")
        start = time.monotonic()
        try:
            exercise(page, gateway, args, report, open_ui)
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
