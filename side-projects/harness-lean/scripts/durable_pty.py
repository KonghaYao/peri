"""Exercise the real Peri TUI on a controlling Linux PTY with a loopback model.

Launch only in an isolated HOME with a new database. The controlled model
requests real Write and Bash tools against files in this temporary directory.
No account, network model, or live session is required. The first test closes
the last PTY master during pending model requests, then reopens the same DB.
"""
import argparse
from contextlib import closing, contextmanager
import fcntl
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import pty
from queue import Queue
import re
import select
import signal
import sqlite3
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory
import termios
import threading
import time

MARKER = "H075-original-input-74e6"
RECOVERY = "会话从中断后的已提交历史继续"
FINAL = "H075-recovered-839c"
QUIET = 2.0


def require(test, detail):
    if not test:
        raise RuntimeError(detail)


def stream(text, tool=None):
    block = {"type": "text", "text": ""}
    delta = {"type": "text_delta", "text": text}
    if tool:
        block = {"type": "tool_use", "id": tool[0], "name": tool[1], "input": {}}
        delta = {"type": "input_json_delta", "partial_json": json.dumps(tool[2])}
    events = [
        ("message_start", {"message": {"id": "fixture-turn", "type": "message",
         "role": "assistant", "model": "fixture-model", "content": [],
         "usage": {"input_tokens": 100, "output_tokens": 0}}}),
        ("content_block_start", {"index": 0, "content_block": block}),
        ("content_block_delta", {"index": 0, "delta": delta}),
        ("content_block_stop", {"index": 0}),
        ("message_delta", {"delta": {"stop_reason": "tool_use" if tool else "end_turn"},
                           "usage": {"input_tokens": 100, "output_tokens": 7}}),
        ("message_stop", {}),
    ]
    return b"".join(f"event: {kind}\ndata: {json.dumps(dict(event, type=kind))}\n\n".encode()
                    for kind, event in events)


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        try:
            require(self.path == "/v1/messages", f"Unexpected endpoint: {self.path}")
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            if "<session_title_directive>" in json.dumps(body):
                self.reply(stream(""))
                return
            answer = Queue()
            self.server.inbox.put((self.headers.get("x-session-id"), body, answer))
            response = answer.get(timeout=45)
            if response is not None:
                self.reply(response)
        except Exception as exc:
            self.server.errors.put(str(exc))

    def reply(self, data):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(data)


@contextmanager
def model(root):
    with ThreadingHTTPServer(("127.0.0.1", 0), Provider) as server:
        server.inbox, server.errors = Queue(), Queue()
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        settings = {"config": {"providers": [{
            "id": "fixture", "type": "anthropic", "apiKey": "test-only",
            "baseUrl": f"http://127.0.0.1:{server.server_port}",
            "models": {"opus": "fixture-model", "haiku": "fixture-title"},
        }]}}
        (root / ".peri").mkdir()
        (root / ".peri/settings.json").write_text(json.dumps(settings), encoding="utf-8")
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()
        require(server.inbox.empty(), "Extra main model request")
        if not server.errors.empty():
            raise RuntimeError(server.errors.get())


class Terminal:
    def __init__(self, binary, root, session=None):
        self.fd, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 140, 1100, 750))
        env = dict(PATH="/usr/bin:/bin", TERM="xterm-256color", LANG="C.UTF-8",
                   COLORTERM="truecolor", HOME=str(root), TMPDIR=str(root),
                   USER="researcher", SHELL="/bin/bash", PERI_IMAGE="off")
        # Use an exec launcher so subprocess creation is safe with provider threads.
        setup = ("import os,fcntl,termios,sys; os.setsid(); "
                 "fcntl.ioctl(0,termios.TIOCSCTTY,0); os.execv(sys.argv[1],sys.argv[1:])")
        cmd = [sys.executable, "-I", "-c", setup, binary, "--db-path", root / "threads.db"]
        if session:
            cmd.extend(["--resume", session])
        self.screen = bytearray()
        try:
            self.proc = subprocess.Popen(cmd, stdin=slave, stdout=slave, stderr=slave,
                                         cwd=root, env=env)
        except BaseException:
            os.close(self.fd)
            raise
        finally:
            os.close(slave)

    def tick(self):
        if select.select([self.fd], [], [], 0.04)[0]:
            data = os.read(self.fd, 65536)
            if b"\x1b[6n" in data:
                os.write(self.fd, b"\x1b[1;1R")
            self.screen += data
            del self.screen[:-180000]
        require(self.proc.poll() is None, f"Unexpected exit {self.proc.returncode}")

    def wait(self, predicate, name, timeout=18):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            self.tick()
            result = predicate()
            if result:
                return result
        raise RuntimeError(f"Timeout: {name}")

    def pause(self, seconds):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            self.tick()

    def send(self, text):
        os.write(self.fd, text.encode())

    def hangup(self):
        os.close(self.fd)
        self.fd = None
        rc = self.proc.wait(timeout=8)
        require(rc == -signal.SIGHUP, f"Expected SIGHUP, observed {rc}")

    def stop(self):
        self.proc.terminate()
        rc = self.proc.wait(timeout=8)
        require(rc == 0, f"Expected clean exit, observed {rc}")

    def __enter__(self):
        return self

    def __exit__(self, kind, *_):
        if kind:
            text = self.screen.decode(errors="replace")
            text = re.sub(r"\x1b\[[?=>]?[0-9;:]*[A-Za-z]|[─━ ]{3,}", "", text)
            print("TUI tail", repr(text[-500:]), file=sys.stderr)
        if self.fd is not None:
            os.close(self.fd)
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait(timeout=8)


def snapshot(root):
    path = root / "threads.db"
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("BEGIN")
        threads = db.execute("SELECT id,agent_status,work_state FROM threads "
                             "WHERE parent_thread_id IS NULL").fetchall()
        require(len(threads) == 1, f"Expected one root, got {threads}")
        sid, status, state = threads[0]
        rows = db.execute("SELECT message_id,role,content FROM messages WHERE thread_id=? "
                          "AND excluded=0 ORDER BY rowid", (sid,)).fetchall()
        pending = db.execute("SELECT id FROM thread_mq WHERE thread_id=?", (sid,)).fetchall()
        return sid, status, state, rows, pending


def reminders(rows):
    result = []
    for key, role, content in rows:
        if role != "system_reminder":
            continue
        r = json.loads(content)["reminder"]
        if r["source"] == "session_recovery" and r["kind"] == "entry":
            result.append(key)
    return result


def exchanges(root, sid, call):
    """Inspect all physical rows, including excluded history."""
    with closing(sqlite3.connect((root / "threads.db").as_uri() + "?mode=ro", uri=True)) as db:
        rows = db.execute("SELECT role, content FROM messages WHERE thread_id=? "
                          "ORDER BY rowid", (sid,)).fetchall()
    roles = []
    for role, payload in rows:
        message = json.loads(payload).get("message", {})
        if role == "tool" and message.get("tool_call_id") == call:
            roles.append(role)
        blocks = message.get("content")
        if role == "assistant" and isinstance(blocks, list):
            for block in blocks:
                if block.get("type") == "tool_use" and block.get("id") == call:
                    roles.append(role)
    return roles


def result(messages, call):
    blocks = [block for message in json.loads(messages) if isinstance(message["content"], list)
              for block in message["content"] if block.get("type") == "tool_result"
              and block.get("tool_use_id") == call]
    require(len(blocks) == 1 and blocks[0].get("is_error") is False, f"Missing success: {call}")
    return blocks[0]["content"]


def request(tui, server, root, sid, prior, count):
    tui.wait(lambda: not server.inbox.empty(), "main model request")
    owner, body, answer = server.inbox.get_nowait()
    current, status, state, rows, pending = snapshot(root)
    require(owner == current and sid in (None, current), "Wrong HTTP or DB session")
    require((status, state) == ("active", "working"), f"Not active/working: {status}/{state}")
    require(not pending and rows[:len(prior)] == prior, "Lost history or pending MQ")
    require(sum(r == "user" and MARKER in c for _, r, c in rows) == 1, "Input duplicated/lost")
    ids = reminders(rows)
    require(len(ids) == len(set(ids)) == count, f"Recovery reminder IDs: {ids}")
    messages = json.dumps(body["messages"], ensure_ascii=False)
    require(messages.count(MARKER) == 1 and messages.count(RECOVERY) == count,
            "Request lacks original input or has wrong recovery state")
    require(server.inbox.empty(), "Overlapping requests")
    print(f"pid={tui.proc.pid} session={current} state={state} rows={len(rows)} "
          f"recovery_entries={len(ids)} mq={len(pending)}", flush=True)
    return current, rows, answer, messages


def finish(tui, server, root, sid, prior, answer):
    answer.put(stream(FINAL))
    tui.wait(lambda: snapshot(root)[2] == "idle", "idle after response")
    tui.pause(0.5)
    current, _, state, rows, pending = snapshot(root)
    require((current, state, pending) == (sid, "idle", []), "Session not settled")
    require(rows[:len(prior)] == prior, "Prefix changed")
    require(sum(role == "assistant" and FINAL in c for _, role, c in rows) == 1,
            "Missing/duplicated assistant commit")
    require(server.inbox.empty(), "Unexpected additional call")
    tui.stop()
    return rows


def repeat(binary, root, server, n):
    sid, prior = None, []
    for i in range(n + 1):
        with Terminal(binary, root, sid) as t:
            if sid is None:
                t.pause(2)
                t.send(MARKER + "\r")
            sid, prior, answer, _ = request(t, server, root, sid, prior, i)
            if i == n:
                prior = finish(t, server, root, sid, prior, answer)
                break
            t.hangup()
            answer.put(None)  # The connection stayed pending until the process died.
            require(snapshot(root) == (sid, "active", "working", prior, []),
                    "Unexpected state across SIGHUP")
    with Terminal(binary, root, sid) as t:
        t.wait(lambda: FINAL.encode() in t.screen, "idle reopen displayed the final answer")
        t.pause(QUIET)
        require(snapshot(root) == (sid, "active", "idle", prior, []), "Idle reentry changed data")
        require(server.inbox.empty(), "Idle reentry started a new turn")
        t.stop()
    require(snapshot(root) == (sid, "active", "idle", prior, []), "State changed on exit")
    print(f"PASS: {n} SIGHUPs, {n} resumes, 1 final answer, idle reopen quiet {QUIET}s")


def committed_write(binary, root, server):
    """Positive control. The action and its receipt were both durable."""
    target = root / "action.txt"
    with Terminal(binary, root) as t:
        t.pause(2)
        t.send(MARKER + "\r")
        sid, rows, answer, _ = request(t, server, root, None, [], 0)
        args = {"file_path": str(target), "content": "committed\n", "append": True}
        answer.put(stream("", ("write-01", "Write", args)))
        sid, rows, held, body = request(t, server, root, sid, rows, 0)
        require(target.read_bytes() == b"committed\n", "Expected one Write")
        require(exchanges(root, sid, "write-01") == ["assistant", "tool"], "No Write receipt")
        before = result(body, "write-01")
        t.hangup()
        held.put(None)
    with Terminal(binary, root, sid) as t:
        sid, rows, answer, body = request(t, server, root, sid, rows, 1)
        require(result(body, "write-01") == before, "Changed Write receipt on resume")
        finish(t, server, root, sid, rows, answer)
    require(target.read_bytes() == b"committed\n", "Write repeated")
    print("PASS: committed Write, SIGHUP, tool exchange preserved, one line")


def unknown_write(binary, root, server, retry):
    """The external append wins the race, but the local receipt does not.

    All commands are fixed literals operating inside the fresh test directory.
    Hold the shell in sleep so the parent sees the completed append before
    Peri can receive its result. A later retry is an explicit NEW call.
    """
    target = root / "receipt.txt"
    one = b"effect-07\n"
    command = "printf 'effect-07\\n' >> receipt.txt"
    with Terminal(binary, root) as t:
        t.pause(2)
        t.send(MARKER + "\r")
        sid, prior, answer, _ = request(t, server, root, None, [], 0)
        answer.put(stream("", ("external-01", "Bash", {"command": command + "; sleep 3"})))
        t.wait(lambda: target.exists() and target.read_bytes() == one, "first append")
        t.hangup()
    require(snapshot(root) == (sid, "active", "working", prior, []),
            "Did not hit the no-receipt window")
    require(not exchanges(root, sid, "external-01"), "Old exchange in physical history")
    with Terminal(binary, root, sid) as t:
        sid, rows, answer, body = request(t, server, root, sid, prior, 1)
        require("external-01" not in body and target.read_bytes() == one,
                "Old exchange visible or append already repeated")
        if retry:
            answer.put(stream("", ("external-02", "Bash", {"command": command})))
            sid, rows, answer, body = request(t, server, root, sid, rows, 1)
            result(body, "external-02")
            require(exchanges(root, sid, "external-02") == ["assistant", "tool"],
                    "New action missing from DB")
        finish(t, server, root, sid, rows, answer)
    require(not exchanges(root, sid, "external-01"), "Late receipt changed the scenario")
    expected = 2 if retry else 1
    require(target.read_bytes() == one * expected, "Unexpected number of physical writes")
    print(f"PASS: unacknowledged append, SIGHUP, explicit new call={retry}, lines={expected}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("peri", type=Path)
    args = parser.parse_args()
    binary = args.peri.resolve(strict=True)
    print("peri SHA256", hashlib.sha256(binary.read_bytes()).hexdigest(), flush=True)
    for case, params in [(repeat, (3,)), (committed_write, ()),
                         (unknown_write, (False,)), (unknown_write, (True,))]:
        with TemporaryDirectory(prefix="h075-pty-") as directory:
            root = Path(directory).resolve()
            with model(root) as server:
                case(binary, root, server, *params)


if __name__ == "__main__":
    main()
