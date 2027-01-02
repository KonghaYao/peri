#!/usr/bin/env python3
"""Exercise peri-daemon with real terminals and a delayed loopback provider.

Run on Linux with Python 3.11+, pyte==0.8.2, peri-daemon and node on PATH.
The test uses its own HOME, settings, session database and working directories.
"""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import secrets
import select
import signal
import sqlite3
import subprocess
import tempfile
import termios
import time

import pyte

from swarm_mini import Mini, STUB, get_json, require, wait_for


ACK = "stub-code-saved"
QUESTION = "What verification code did I give you? Reply with the code only."
TIMEOUT = 30


def eventually(check, description, tick=lambda: time.sleep(0.05)):
    deadline = time.monotonic() + TIMEOUT
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        tick()
    raise RuntimeError(f"Timed out waiting for {description}")


@contextmanager
def delayed_model(stack):
    def ready():
        try:
            return get_json(stack.model, "/healthz")["status"] == "ok"
        except OSError:
            return False

    # Keep the first SSE response in progress until the terminal has gone.
    env = dict(stack.env, PERI_STUB_PORT=str(stack.model), PERI_STUB_CHUNK="5",
               PERI_STUB_CHUNK_DELAY_MS="800")
    with (stack.root / "stub.log").open("w") as log:
        model = subprocess.Popen(["node", str(STUB)], cwd=stack.root, env=env,
                                 stdout=log, stderr=subprocess.STDOUT)
        try:
            wait_for(model, ready, "loopback model")
            yield model
        finally:
            model.send_signal(signal.SIGCONT)
            model.terminate()
            model.wait(timeout=10)


class Terminal:
    def __init__(self, env, cwd, *args, cols=132, rows=42):
        def controlling_terminal():
            os.setsid()
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        self.master, slave = pty.openpty()
        try:
            termios.tcsetwinsize(slave, (rows, cols))
            self.proc = subprocess.Popen(
                ["peri-daemon", *args], cwd=cwd, env=env, stdin=slave, stdout=slave,
                stderr=slave, preexec_fn=controlling_terminal,
            )
        except BaseException:
            os.close(self.master)
            raise
        finally:
            os.close(slave)
        self.screen = pyte.Screen(cols, rows)
        self.screen.write_process_input = lambda data: self.send(data.encode())
        self.stream = pyte.ByteStream(self.screen)

    def send(self, data):
        require(os.write(self.master, data) == len(data), "Short PTY write")

    def pump(self, *, exiting=False):
        if select.select([self.master], [], [], 0.05)[0]:
            try:
                data = os.read(self.master, 65536)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                data = b""
            if not data and exiting:
                self.proc.wait(timeout=10)
                return
            require(data, f"Unexpected PTY EOF (exit {self.proc.poll()})")
            self.stream.feed(data)

    def display(self):
        # Read cells directly. pyte 0.8.2's display crashes on an empty
        # continuation cell when a narrow glyph replaces a wide one.
        return "\n".join("".join(self.screen.buffer[y][x].data
                                 for x in range(self.screen.columns)).rstrip()
                         for y in range(self.screen.lines))

    def expect(self, *texts):
        def visible():
            screen = self.display()
            return all(text in screen for text in texts)

        eventually(visible, f"visible terminal text {texts}", self.pump)

    def type_text(self, text):
        self.send(b"\x1b[200~" + text.encode() + b"\x1b[201~")
        self.expect(text)

    def detach(self):
        self.send(b"\x1d")
        require(self.wait_exit() == 0, "Ctrl+] did not exit successfully")

    def wait_exit(self):
        # Keep reading through the last redraw and terminal reset. Waiting
        # only on the process can leave its stdout blocked on a full PTY.
        eventually(lambda: self.proc.poll() is not None, "viewer exit",
                   lambda: self.pump(exiting=True))
        return self.proc.returncode

    def __enter__(self):
        return self

    def __exit__(self, kind, *_):
        if kind:
            print(self.display().strip())
        os.close(self.master)
        try:
            self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
            raise


def stored_reply(env, answer):
    db = Path(env["HOME"]) / ".peri/threads/threads.db"
    if not db.is_file():
        return None
    with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True)) as connection:
        return connection.execute(
            "SELECT thread_id FROM messages WHERE role='assistant' AND instr(content, ?) > 0",
            (answer,),
        ).fetchone()


def alive(pid):
    # In containers PID 1 may not immediately reap an exited background worker.
    try:
        return Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0] != "Z"
    except (FileNotFoundError, ProcessLookupError):
        # The kernel can reap the process between opening and reading stat.
        return False


def verify(stack, model):
    project = stack.root / "original-project"
    other = stack.root / "second-directory"
    project.mkdir()
    other.mkdir()
    env = dict(stack.env, TERM="xterm-256color", COLORTERM="truecolor", LC_ALL="C.UTF-8",
               PERI_IMAGE="off", PERI_PROGRAM_STATUS="off")
    code = secrets.token_hex(16)
    challenge = f"Remember the verification code {code} for our next turn. Acknowledge receipt."
    draft = "未发送的草稿-" + secrets.token_hex(8)

    def command(name, check=True):
        return subprocess.run(["peri-daemon", name], env=env, cwd=other, timeout=TIMEOUT,
                              capture_output=True, text=True, check=check)

    def status(attached):
        def matching():
            data = json.loads(command("status").stdout)
            require(Path(data["cwd"]).samefile(project), "Worker changed project")
            pids = data["pid"], data["tui_pid"]
            require(pids[0] != pids[1] and all(alive(pid) for pid in pids),
                    "Worker or Peri TUI is missing")
            return pids if data["attached"] is attached else None

        return eventually(matching, f"attached={attached}")

    def turns():
        return get_json(stack.model, "/__stats")["turns"]

    try:
        with Terminal(env, project) as first:
            first.expect(project.name, "stub-model")
            original = status(True)
            first.type_text(challenge)
            first.send(b"\r")
            first_call = eventually(turns, "first model request", first.pump)
            require(len(first_call) == 1 and first_call[0]["reply"] == ACK and first_call[0]["stream"],
                    "Expected exactly one streaming challenge request")
            model.send_signal(signal.SIGSTOP)
            # Closing the controlling terminal here simulates losing a terminal
            # window while the provider still owes the rest of the response.
        require(status(False) == original, "Closing the terminal replaced the process")
        require(not stored_reply(env, ACK), "First answer completed before terminal loss")
        model.send_signal(signal.SIGCONT)
        session = eventually(lambda: stored_reply(env, ACK), "unattended durable answer")
        require(status(False) == original, "Worker changed during the background turn")
        print(f"PASS detached turn committed with worker={original[0]}, tui={original[1]}", flush=True)

        with Terminal(env, other, "resume") as second:
            second.expect(project.name, ACK, code)
            require(status(True) == original, "Resume launched another TUI")
            second.type_text(QUESTION)
            second.send(b"\r")
            recall = eventually(lambda: stored_reply(env, code), "recalled code")
            require(recall == session, "Follow-up landed in a different session")
            eventually(lambda: second.display().count(code) == 2,
                       "original prompt and recalled code on screen", second.pump)
            second.type_text(draft)
            second.detach()
        require(status(False) == original, "Ctrl+] failed to detach")
        print("PASS cross-directory resume, prior transcript and correct follow-up", flush=True)

        with Terminal(env, other, "resume", cols=112, rows=36) as third:
            third.expect(project.name, ACK, draft)
            require(status(True) == original, "Draft restored in a different process")
            command("start")
            require(status(True) == original and third.proc.poll() is None,
                    "Idempotent start disturbed an attached terminal")
            with Terminal(env, other) as fourth:
                fourth.expect(project.name, ACK, draft)
                third.wait_exit()
                require(status(True) == original, "Takeover disturbed the worker")
                fourth.type_text("-continued")
                fourth.expect(draft + "-continued")
                # Lose the PTY in the middle of a bracketed paste, with a
                # complete earlier draft. A following key must still edit it.
                fourth.send(b"\x1b[200~-partial")
                time.sleep(0.2)
        require(status(False) == original, "Mid-paste terminal close stopped the worker")
        with Terminal(env, other, "resume") as fifth:
            fifth.expect(draft + "-continued-partial")
            fifth.send(b"x")
            fifth.expect(draft + "-continued-partialx")
            fifth.screen.resize(lines=32, columns=108)
            termios.tcsetwinsize(fifth.master, (32, 108))
            fifth.send(b"y")
            fifth.expect(draft + "-continued-partialxy")
            fifth.detach()
        require(status(False) == original, "Second detach failed")
        require([row.get("reply") for row in turns()] == [ACK, code],
                "A request was duplicated, dropped, or submitted without Enter")
        print("PASS resized terminal, takeover, interrupted paste, draft and exactly two model calls", flush=True)
    except BaseException:
        model.send_signal(signal.SIGCONT)
        command("stop", check=False)
        raise
    command("stop")
    eventually(lambda: not any(alive(pid) for pid in original), "worker and TUI shutdown")
    print("PASS stop ended both processes")


def concurrent_start(stack):
    env = dict(stack.env, TERM="xterm-256color", PERI_IMAGE="off")

    def run(name):
        return subprocess.run(["peri-daemon", name], cwd=stack.root, env=env, timeout=40,
                              text=True, capture_output=True, check=True).stdout

    require(json.loads(run("status")) is None, "Expected no active worker")
    try:
        with ThreadPoolExecutor(max_workers=6) as pool:
            results = [json.loads(result) for result in pool.map(run, ["start"] * 6)]
        ids = {(row["pid"], row["tui_pid"]) for row in results}
        require(len(ids) == 1 and not any(row["attached"] for row in results),
                "Concurrent starts did not converge on a single detached workbench")
        with Terminal(env, stack.root, "resume") as terminal:
            terminal.expect("stub-model")
            terminal.detach()
        require(json.loads(run("status"))["tui_pid"] == results[0]["tui_pid"],
                "Starting headless and attaching spawned a second TUI")
    finally:
        run("stop")
    require(json.loads(run("status")) is None, "Stop left a live endpoint")
    print("PASS six simultaneous starts and first headless attach")


def workspace_tools(stack):
    env = dict(stack.env, TERM="xterm-256color", PERI_IMAGE="off")
    project = stack.root / "work"
    other = stack.root / "elsewhere"
    project.mkdir()
    other.mkdir()
    witness = project / "witness.txt"

    def status():
        reply = subprocess.run(["peri-daemon", "status"], env=env, cwd=other, timeout=10,
                               capture_output=True, text=True, check=True)
        return json.loads(reply.stdout)

    def completed(name):
        for row in get_json(stack.model, "/__stats")["turns"]:
            if row.get("directive") == name and row["kind"] == "final":
                return row

    try:
        with Terminal(env, project) as original:
            original.expect("stub-model")
            original.detach()
        with Terminal(env, other, "resume") as requester:
            requester.expect("stub-model", "Bypass")
            requester.send(b"\x1b[Z")  # Shift+Tab selects the TUI's Default permission mode.
            eventually(lambda: "Bypass" not in requester.display() and "stub-model" in requester.display(),
                       "interactive approval mode", requester.pump)
            requester.type_text("[[tool:write]]")
            requester.send(b"\r")
            requester.expect("Approval Required", "witness.txt")
            requester.detach()
        with Terminal(env, other, "resume") as ui:
            ui.expect("Approval Required", "witness.txt")
            require(not witness.exists(), "Detach approved the pending Write")
            ui.send(b"\r")
            first = eventually(lambda: completed("write"), "workspace Write", ui.pump)
            ui.expect(first["reply"])
            print("PASS approval survived disconnect and Write waited for confirmation")
            require(witness.is_file() and witness.read_text() == "mini-local",
                    "Write missed original workspace")
            require(not (other / "witness.txt").exists(), "Write followed the viewer cwd")
            ui.type_text("[[tool:read]]")
            ui.send(b"\r")
            second = eventually(lambda: completed("read"), "workspace Read", ui.pump)
            require(second["resultMatches"], "Original file did not reach model")
            ui.expect(second["reply"])
            eventually(lambda: stored_reply(env, second["reply"]), "completed Read turn", ui.pump)
            print("PASS real Write and Read operate in the original workspace")
            ui.type_text("/exit")
            ui.send(b"\r")
            require(ui.wait_exit() == 0, "TUI exit left the viewer running")
        eventually(lambda: status() is None, "workbench exit")
        with Terminal(env, other, "resume") as missing:
            require(missing.wait_exit() != 0, "Resume accepted an exited workbench")
        require(status() is None, "Resume started a replacement process")
        print("PASS /exit ends the workbench and resume never starts a replacement")
    finally:
        if status() is not None:
            subprocess.run(["peri-daemon", "stop"], env=env, cwd=other, timeout=40, check=True)


def first_run(root):
    home = root / "fresh-home"
    home.mkdir()
    env = dict(HOME=str(home), TERM="xterm-256color", PERI_IMAGE="off",
               PATH=os.environ["PATH"], TMPDIR=str(root), LC_ALL="C.UTF-8")

    def run(action):
        return subprocess.run(["peri-daemon", action], env=env, cwd=root, check=True,
                              capture_output=True, text=True, timeout=40).stdout

    started = json.loads(run("start"))
    run("stop")
    eventually(lambda: not alive(started["tui_pid"]), "first-run wizard exit")
    require(json.loads(run("status")) is None, "Setup wizard leaked a worker")
    print("PASS graceful stop during first-run setup")


def main():
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix="pd-") as root:
        stack = Mini(Path(root).resolve())
        with delayed_model(stack) as model:
            verify(stack, model)
            concurrent_start(stack)
        with stack.provider():
            workspace_tools(stack)
        first_run(stack.root)


if __name__ == "__main__":
    main()
