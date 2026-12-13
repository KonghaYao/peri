"""Start the real CLI with its ready notification directed to a private pipe."""
from contextlib import contextmanager
import os
import queue
import re
import subprocess
import threading

# No test switch in the HTTP service. The parent holds the same launch code
# a human would copy from the TTY, without putting it in logs, URLs or argv.
ENTRY = """
import { runCli } from './bridge/server.mjs'
if (process.stdout.isTTY) throw Error('Test runner requires a pipe')
await runCli(process.argv.slice(1), undefined, ({ origin, pairingCode }) => {
  process.stdout.write(origin + '/ ' + pairingCode + '\\n')
})
"""


@contextmanager
def paired_client(root, env, args, log, timeout=15):
    with log.open("w") as errors, subprocess.Popen(
            ["node", "--input-type=module", "-e", ENTRY, "--", *args], cwd=root, env=env,
            stdout=subprocess.PIPE, stderr=errors, text=True) as node:
        ready = queue.Queue()
        threading.Thread(target=lambda: ready.put(node.stdout.readline()), daemon=True).start()
        try:
            try:
                line = ready.get(timeout=timeout)
            except queue.Empty:
                raise RuntimeError("Timed out starting the local service") from None
            if not re.fullmatch(r"http://127\.0\.0\.1:\d+/ [A-Za-z0-9_-]{24}\n", line):
                raise RuntimeError("Bridge startup failed: " + log.read_text()[-380:])
            url, code = line.split()

            def open_ui(page):
                page.goto(url)
                field = page.locator('input[type="password"][aria-label="本次配对码"]')
                field.wait_for()
                try:
                    field.fill(code)
                except Exception:
                    raise RuntimeError("Could not enter the launch code") from None
                page.get_by_role("button", name=re.compile(r"^(连接 Peri|重试连接)$")).click()
                field.wait_for(state="detached")
                assert code not in page.url
                assert not page.evaluate("""code => [localStorage, sessionStorage].some(
                    store => Object.values(store).some(value => value.includes(code)))""", code)

            yield open_ui
        finally:
            stopping = node.poll() is None
            if stopping:
                node.terminate()
            status = node.wait(105)
        # Windows terminate() kills the fixture process without delivering SIGTERM.
        if status and not (stopping and status == 1 and os.name == "nt"):
            raise RuntimeError(f"Client exited with status {status}")
