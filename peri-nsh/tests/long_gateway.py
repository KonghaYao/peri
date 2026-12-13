"""Loopback Managed Agents fixture, upstream of the production Node bridge."""
from contextlib import contextmanager
from pairing import paired_client
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import tempfile
import threading
import time
from urllib.parse import parse_qs, urlsplit
from uuid import NAMESPACE_URL, UUID, uuid5

TITLE = "发布前的体验检查"
QUESTION = "历史记录已核对，请整理最后两项。"
REPLY = "已整理完毕，建议确认发布时间，并通知体验团队。"
API = "/v1/agents/sessions"


def label(n):
    return f"记录 {n:05d}"


def turn(session, token, number):
    timestamp = 1797000000 + number
    return dict(id=f"turn_input_{token}", object="agent.session.turn", agent_id="root",
                session_id=session, status="completed", created_at=timestamp, started_at=timestamp,
                completed_at=timestamp, subagent_id=None, error=None, usage=None)


def message(key, role, text):
    user = role == "user"
    token = key.removeprefix("turn_input_")
    return dict(type="message", turn_id=key, id=("itim_input_" if user else "itim_") + token,
                role=role, status="completed", phase=None if user else "final_answer",
                content=[dict(type="input_text" if user else "output_text", text=text)])


def transcript(session, count):
    """One turn per pair. Extra tool calls do not count towards the message total."""
    items, turns = [], []
    for i in range(1, count // 2 + 1):
        turns.append(turn(session, UUID(int=i, version=4), i))
        key = turns[-1]["id"]
        query = f"{label(i * 2 - 1)} · 请核对第 {i} 批反馈，标出需要复查的地方。"
        items.append(message(key, "user", query))
        text = f"{label(i * 2)} · 这一批已核对，建议再次检查窄屏下的文字和按钮间距。"
        if i % 10 == 0:
            items.extend([
                dict(type="function_call", id=f"itim_{UUID(int=count + 2*i, version=4)}",
                     turn_id=key, name="Read", call_id=f"read{i}",
                     arguments={"file_path": "feedback.md"}, status="completed"),
                dict(type="function_call_output", id=f"itim_{UUID(int=count + 2*i + 1, version=4)}",
                     turn_id=key, call_id=f"read{i}", error=None,
                     output=f"反馈单 {i} · 工具回读", status="completed"),
            ])
            text += "\n\n**复查清单**\n\n- 打开历史会话\n- 检查草稿是否保留\n\n```sh\ncat feedback.md\n```"
        elif i % 3 == 0:
            text += "\n\n1. 保存当前草稿\n2. 刷新后查看 `feedback.md`"
        items.append(message(key, "assistant", text))
    return items, turns


def raw_item(item, seq):
    """The fixture stores a single complete raw row per official item."""
    if item["type"] == "message":
        kind = "message"
        payload = dict(role=item["role"], text=item["content"][0]["text"])
        if item["role"] == "user":
            payload.update(inputId=item["id"].removeprefix("itim_input_"))
        else:
            payload.update(messageId=item["id"], complete=True)
    elif item["type"] == "function_call":
        kind = "tool_call"
        payload = dict(toolCallId=item["call_id"], title=item["name"], input=item["arguments"],
                       status="in_progress")
    else:
        kind = "tool_result"
        payload = dict(toolCallId=item["call_id"], output=item["output"], status="completed")
    return dict(id=item["id"], itemId=item["id"], kind=kind, source=dict(agentId="root", taskId=None),
                seq=seq, payload=payload, createdAt="2026-12-12T00:00:00Z", truncated=False)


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
        self.reads = []
        self.served = set()
        self.changed = threading.Condition()
        self.submissions = {}
        self.prompts = []
        self.index()

    def index(self):
        self.session["lastItemSeq"] = len(self.items)
        self.positions = {kind: {r["id"]: i for i, r in enumerate(rows, 1)}
                          for kind, rows in (("items", self.items), ("turns", self.turns))}

    def submit(self, token, text):
        """POST owns the history mutation, even if its HTTP response is lost."""
        with self.changed:
            if token in self.submissions:
                return "existing" if self.submissions[token][0] == text else "conflict"
            current = turn(self.sid, token, len(self.turns) + 1)
            key = current["id"]
            if key in self.positions["turns"]:
                return "conflict"
            reply = message(key, "assistant", REPLY)
            self.prompts.append(text)
            self.turns.append(current)
            self.items.extend([message(key, "user", text), reply])
            self.index()
            self.submissions[token] = (text, len(self.items), current, reply)
            self.changed.notify_all()
            return "inserted"

    def next_reply(self, after):
        with self.changed:
            return self.changed.wait_for(
                lambda: next(((current, reply) for _, seq, current, reply in self.submissions.values()
                              if seq > after), None), timeout=8)

    def history(self, kind, args):
        """Apply an exclusive item or turn cursor in either order, as in Mini."""
        items = kind == "items"
        rows = self.items if items else self.turns
        order = args.get("order", ["desc"])[0]
        limit = int(args.get("limit", ["200" if items else "20"])[0])
        if "cursor" in args or order not in ("asc", "desc") or not 1 <= limit <= 500:
            raise ValueError("Invalid window")
        after = args.get("after", [None])[0]
        if items and "afterSeq" in args:
            if after is not None and after != args["afterSeq"][0]:
                raise ValueError("Conflicting cursors")
            after = args["afterSeq"][0]
        if after is None:
            cursor = 0 if order == "asc" else len(rows) + 1
        elif items and after.isdecimal():
            cursor = int(after)
        else:
            cursor = self.positions[kind][after]
        if order == "asc":
            indices = range(cursor + 1, len(rows) + 1)
        else:
            indices = range(min(cursor - 1, len(rows)), 0, -1)
        more = len(indices) > limit
        selected = indices[:limit]
        data = [rows[i - 1] for i in selected]
        result = dict(object="list", data=data, has_more=more, hasMore=more)
        if more:
            result["nextCursor"] = selected[-1] if items else data[-1]["id"]
        if items:
            # Each call is followed by its output. A page cut between them
            # projects an incomplete call until the two pages are joined.
            edge = -1 if order == "asc" else 0
            if data and data[edge]["type"] == "function_call":
                data[edge] = dict(data[edge], status="incomplete")
            self.served.update(row["id"] for row in data if row["type"] == "message")
            result.update(order=order, logicalId=self.sid, lastItemSeq=len(rows),
                          items=[raw_item(rows[i - 1], i) for i in selected])
        self.pages[kind] += 1
        self.reads.append(dict(kind=kind, order=order, count=len(data), limit=limit,
                               start=selected[0] if selected else None, end=selected[-1] if selected else None))
        return result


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
            # A new reader subscribes at the tail before POST. Reconnects
            # with an explicit cursor replay only submissions after that row.
            with server.changed:
                tail = str(server.session["lastItemSeq"])
            after = parse_qs(url.query, keep_blank_values=True).get("afterSeq", [tail])[0]
            return self.stream(int(after)) if after.isdecimal() else self.reply({}, 400)
        if url.path.startswith(path + "/turns/"):
            index = server.positions["turns"].get(url.path.split("/")[-1])
            if not index:
                return self.reply({}, 404)
            server.reads.append(dict(kind="turn", count=1))
            return self.reply(server.turns[index - 1])
        if url.path not in (path + "/items", path + "/turns"):
            return self.reply({}, 404)
        try:
            with server.changed:
                page = server.history(url.path.split("/")[-1], parse_qs(url.query, keep_blank_values=True))
        except (ValueError, KeyError):
            return self.reply(dict(error={"code": "invalid_query"}), 400)
        self.reply(page)

    def do_POST(self):
        server = self.server
        if self.path != API + "/" + server.sid + "/events":
            return self.reply({}, 404)
        if self.headers.get("Authorization") != "Bearer " + server.key:
            return self.reply({}, 401)
        event = json.loads(self.rfile.read(int(self.headers["Content-Length"])))["events"][0]
        token = self.headers["Idempotency-Key"]
        try:
            UUID(token)
        except ValueError:
            token = str(uuid5(NAMESPACE_URL, server.sid + "/" + token))
        disposition = server.submit(token, event["input"][0]["content"][0]["text"])
        if disposition == "conflict":
            return self.reply({"error": {"code": "input_conflict"}}, 409)
        self.reply(dict(accepted=True, mode="turn", disposition=disposition, inputId=token), 202)

    def stream(self, after):
        server = self.server
        self.send_response(200)
        self.send_header("x-peri-swarm-contract", "1")
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(b": ready\n\n")
        self.close_connection = True
        result = server.next_reply(after)
        if not result:
            return
        current, reply = result
        key = current["id"]

        def frame(kind, **body):
            event = dict(type="agent.session.turn." + kind, session_id=server.sid, turn_id=key, **body)
            self.wfile.write(b"data: " + json.dumps(event).encode() + b"\n\n")

        for c in reply["content"][0]["text"]:
            frame("output_text.delta", item_id=reply["id"], delta=c)
            time.sleep(.024)
        frame("completed", turn=current)


@contextmanager
def workbench(root, count):
    with tempfile.TemporaryDirectory(prefix="nsh-history-") as path, Gateway(Path(path), count) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        env = {key: os.environ[key] for key in ("PATH", "LANG", "TMPDIR", "SYSTEMROOT") if key in os.environ}
        env.update(HOME=path, PERI_SWARM_API_KEY=server.key, PERI_NSH_MINI_URL=f"http://127.0.0.1:{server.server_port}")
        log = Path(path) / "bridge.log"
        try:
            with paired_client(root, env, ["--cwd", path, "--port", "0"], log) as open_ui:
                yield open_ui, server
        finally:
            server.shutdown()
            thread.join()
