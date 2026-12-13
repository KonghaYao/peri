"""Loopback Managed Agents fixture, upstream of the production Node bridge."""
from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import threading
import time
from urllib.parse import parse_qs, urlsplit
from uuid import UUID

TITLE = "发布前的体验检查"
QUESTION = "历史记录已核对，请整理最后两项。"
REPLY = "已整理完毕，建议确认发布时间，并通知体验团队。"
API = "/v1/agents/sessions"


def label(n):
    return f"记录 {n:05d}"


def transcript(session, count):
    """One turn per pair. Extra tool calls do not count towards the message total."""
    items, turns = [], []
    for i in range(1, count // 2 + 1):
        key = "turn_input_" + str(UUID(int=i))
        turns.append(dict(id=key, session_id=session, status="completed"))
        query = f"{label(i * 2 - 1)} · 请核对第 {i} 批反馈，标出需要复查的地方。"
        items.append(dict(type="message", turn_id=key, id=f"u{i}", role="user",
                          content=[dict(type="input_text", text=query)]))
        text = f"{label(i * 2)} · 这一批已核对，建议再次检查窄屏下的文字和按钮间距。"
        if i % 10 == 0:
            items.extend([
                dict(type="function_call", turn_id=key, name="Read", call_id=f"read{i}",
                     arguments={"file_path": "feedback.md"}, status="completed"),
                dict(type="function_call_output", turn_id=key, call_id=f"read{i}",
                     output=f"反馈单 {i} · 工具回读", status="completed"),
            ])
            text += "\n\n**复查清单**\n\n- 打开历史会话\n- 检查草稿是否保留\n\n```sh\ncat feedback.md\n```"
        elif i % 3 == 0:
            text += "\n\n1. 保存当前草稿\n2. 刷新后查看 `feedback.md`"
        items.append(dict(type="message", turn_id=key, id=f"a{i}", role="assistant",
                          content=[dict(type="output_text", text=text)]))
    return items, turns


class Gateway(ThreadingHTTPServer):
    def __init__(self, project, count):
        super().__init__(("127.0.0.1", 0), Handler)
        self.key = secrets.token_hex(24)
        workspace = hashlib.sha256(str(project.resolve()).encode()).hexdigest()
        self.sid = f"nsh-{workspace}-1797134720000-{UUID(int=1)}"
        self.items, self.turns = transcript(self.sid, count)
        self.session = dict(id=self.sid, logicalId=self.sid, environment={"type": "none"},
                            metadata={"nsh_workspace": workspace, "nsh_title": TITLE},
                            status="idle", last_active_at=1797134720, lastItemSeq=len(self.items))
        self.pages = {"items": 0, "turns": 0}
        self.served = []
        self.submitted = threading.Event()
        self.prompts = []


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def log_message(self, *args):
        pass

    def reply(self, value, status=200):
        data = json.dumps(value, ensure_ascii=False).encode()
        self.send_response(status)
        self.send_header("x-peri-swarm-contract", "1")
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        server = self.server
        url = urlsplit(self.path)
        if url.path == "/healthz":
            return self.reply({"status": "ok"})
        if self.headers.get("Authorization") != "Bearer " + server.key:
            return self.reply({}, 401)
        if url.path == API:
            return self.reply(dict(data=[server.session], has_more=False))
        path = API + "/" + server.sid
        if url.path == path:
            return self.reply(server.session)
        if url.path == path + "/events":
            return self.stream()
        if url.path not in (path + "/items", path + "/turns"):
            return self.reply({}, 404)
        kind = url.path.split("/")[-1]
        args = parse_qs(url.query)
        rows = server.items if kind == "items" else server.turns
        after = args.get("after", [""])[0]
        offset = int(after or 0) if kind == "items" else int(UUID(after[11:])) if after else 0
        limit = int(args["limit"][0])
        if args["order"] != ["asc"] or not (0 < limit <= 500):
            return self.reply({}, 400)
        data = rows[offset:offset + limit]
        end = offset + len(data)
        server.pages[kind] += 1
        if kind == "items":
            server.served.extend(row["id"] for row in data if row["type"] == "message")
        cursor = end if kind == "items" else data[-1]["id"] if data else None
        return self.reply(dict(data=data, has_more=end < len(rows), logicalId=server.sid,
                               nextCursor=cursor if end < len(rows) else None))

    def do_POST(self):
        server = self.server
        if self.path != API + "/" + server.sid + "/events":
            return self.reply({}, 404)
        if self.headers.get("Authorization") != "Bearer " + server.key:
            return self.reply({}, 401)
        event = json.loads(self.rfile.read(int(self.headers["Content-Length"])))["events"][0]
        server.prompts.append(event["input"][0]["content"][0]["text"])
        token = self.headers["Idempotency-Key"]
        try:
            server.token = str(UUID(token))
        except ValueError:
            server.token = str(UUID(int=987654))
        self.reply(dict(accepted=True, mode="turn", disposition="inserted", inputId=server.token), 202)
        server.submitted.set()

    def stream(self):
        server = self.server
        self.send_response(200)
        self.send_header("x-peri-swarm-contract", "1")
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(b": ready\n\n")
        self.close_connection = True
        if not server.submitted.wait(8):
            return
        key = "turn_input_" + server.token

        def frame(kind, **body):
            event = dict(type="agent.session.turn." + kind, session_id=server.sid, turn_id=key, **body)
            self.wfile.write(b"data: " + json.dumps(event).encode() + b"\n\n")

        for c in REPLY:
            frame("output_text.delta", item_id="answer", delta=c)
            time.sleep(.024)
        frame("completed", turn=dict(session_id=server.sid, id=key, status="completed"))


@contextmanager
def workbench(root, count):
    with tempfile.TemporaryDirectory(prefix="nsh-history-") as path, Gateway(Path(path), count) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        env = {key: os.environ[key] for key in ("PATH", "LANG", "TMPDIR", "SYSTEMROOT") if key in os.environ}
        env.update(HOME=path, PERI_SWARM_API_KEY=server.key, PERI_NSH_MINI_URL=f"http://127.0.0.1:{server.server_port}")
        log = Path(path) / "bridge.log"
        with log.open("w") as sink, subprocess.Popen(
                ["node", "bridge/server.mjs", "--cwd", path, "--port", "0"],
                cwd=root, env=env, stdout=sink, stderr=sink) as node:
            try:
                deadline = time.monotonic() + 15
                while "http://127.0.0.1:" not in log.read_text():
                    if node.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError("Node bridge failed to start: " + log.read_text()[-320:])
                    time.sleep(.05)
                origin = log.read_text().split("http://127.0.0.1:")[1].split("/")[0]
                yield f"http://127.0.0.1:{int(origin)}/", server
            finally:
                node.terminate()
                server.shutdown()
                thread.join()
