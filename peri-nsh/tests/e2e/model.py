"""Loopback Chat Completions provider for NSH dogfooding. Mini runs all tools."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from itertools import count
import json
import re
from threading import Event, Thread
import time


WRITE = "帮我写一份版本发布清单，保存到 release.md 并回读核对。"
ASK = "先让我选择发布范围。"
EXPAND = "展开所有检查项。"
SUMMARY = "总结一下。"
REVIEW = "补充回访计划。"
FOLLOW_UP = "列出回访问题。"
CHECKLIST = """# 版本发布清单

- 核对版本号和变更记录
- 在预发布环境验证核心流程
- 确认回滚版本和负责人
"""
SCOPES = ("小范围试用", "全部用户")
CHECKS = ("登录流程", "文件同步", "消息通知")
QUESTIONS = [
    {"header": "发布范围", "question": "这次准备向哪些用户发布？",
     "options": [{"label": name} for name in SCOPES]},
    {"header": "检查项目", "question": "发布前要重点检查哪些功能？", "multiSelect": True,
     "options": [{"label": name} for name in CHECKS]},
]


def text(message):
    content = message.get("content") or ""
    if isinstance(content, str):
        return content.strip()
    return "".join(part if isinstance(part, str) else part.get("text") or part.get("input_text", "")
                   for part in content).strip()


class Model:
    def __init__(self, port):
        self.port = port
        self.calls = []
        self.read = False
        self.referenced = False
        self.answered = False
        self.ids = count(1)
        self.closed = Event()
        self.review = Event()
        self.follow_ups = 0

    def call(self, body, tool, arguments):
        names = [item.get("function", item).get("name", "") for item in body.get("tools", [])]
        name = next((n for n in names if n == tool or n.endswith("__" + tool)), None)
        if not name:
            return f"当前会话没有提供 {tool} 工具。"
        self.calls.append(tool)
        return {"id": f"call_{next(self.ids)}", "type": "function",
                "function": {"name": name, "arguments": json.dumps(arguments, ensure_ascii=False)}}

    def reply(self, body):
        messages = body["messages"]
        if any("<session_title_directive>" in text(m) for m in messages):
            return "准备版本发布"
        if any("<prediction_directive>" in text(m) for m in messages):
            return "检查发布范围"

        # The versioned capability reminder also has role=user.
        start = next((i for i in reversed(range(len(messages))) if messages[i]["role"] == "user"
                      and not text(messages[i]).startswith("<system-reminder")), None)
        if start is None:
            return "请告诉我需要核对的内容。"
        prompt = text(messages[start])
        turn = messages[start + 1:]
        calls = {c["id"]: c["function"]["name"].split("__")[-1]
                 for m in turn if m["role"] == "assistant" for c in m.get("tool_calls") or []}
        results = {calls.get(m.get("tool_call_id")): text(m) for m in turn if m["role"] == "tool"}
        if (prompt.startswith("请核对这份发布节奏。") and "周三进行小范围试用，周五回访。" in prompt
                and "发布节奏" in prompt):
            self.referenced = True
            return "已核对发布节奏，周三试用，周五回访。"
        if prompt == WRITE:
            if not results:
                return self.call(body, "Write", {"file_path": "release.md", "content": CHECKLIST})
            if not re.search(r"Wrote \d+ lines (?:\S*/)?release\.md\b", results.get("Write", "")):
                return "没有确认清单已写入，请检查工作区。"
            if "Read" not in results:
                return self.call(body, "Read", {"file_path": "release.md"})
            # Compare the numbered Read result, never the assistant's own Write arguments.
            lines = re.findall(r"^ *\d+\t(.*)$", results["Read"], re.MULTILINE)
            if "\n".join(lines).rstrip() != CHECKLIST.rstrip():
                return "回读内容与清单不一致，请检查 release.md。"
            self.read = True
            return CHECKLIST + "\n可用以下命令查看文件。\n\n```bash\ncat release.md\n```\n\n核对完成"
        if prompt == ASK:
            if not results:
                return self.call(body, "AskUserQuestion", {"questions": QUESTIONS})
            answers = dict(re.findall(r"\[问: (.+?)\]\n回答: (.+)", results.get("AskUserQuestion", "")))
            scope = answers.get("发布范围")
            checks = answers.get("检查项目", "").split(", ")
            if scope != SCOPES[0] or checks != list(CHECKS[:2]):
                return "发布范围或检查项目还没有选好。"
            self.answered = True
            return f"收到选择。发布范围为**{scope}**，重点检查{'、'.join(checks)}。"
        if prompt == EXPAND:
            return "正在展开检查项，先从版本号和变更记录开始。"
        if prompt == REVIEW:
            return "回访计划已准备好。优先联系小范围试用的用户。"
        if prompt == FOLLOW_UP:
            self.follow_ups += 1
            return "回访问题清单\n\n- 登录时有没有遇到困难？\n- 不同设备之间的文件是否同步？"
        if prompt == SUMMARY:
            return "**发布摘要**\n\n发布前请确认版本号、核心流程和回滚方案。"
        return "请说明要检查的发布事项。"


@contextmanager
def provider():
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            if self.path != "/v1/chat/completions":
                self.send_error(404)
                return
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            reply = model.reply(body)
            tool = isinstance(reply, dict)
            finish = "tool_calls" if tool else "stop"
            common = {"id": f"chatcmpl-{next(model.ids)}", "created": int(time.time()), "model": body["model"]}
            try:
                self.send_response(200)
                if not body.get("stream", True):
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    message = {"role": "assistant", "content": None if tool else reply}
                    if tool:
                        message["tool_calls"] = [reply]
                    choice = {"index": 0, "message": message, "finish_reason": finish}
                    self.wfile.write(json.dumps(dict(common, object="chat.completion", choices=[choice])).encode())
                    return
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()

                def chunk(delta, reason=None):
                    choice = {"index": 0, "delta": delta, "finish_reason": reason}
                    payload = dict(common, object="chat.completion.chunk", choices=[choice])
                    self.wfile.write(f"data: {json.dumps(payload, ensure_ascii=False)}\n\n".encode())

                if tool:
                    arguments = reply["function"]["arguments"]
                    call = dict(reply, index=0, function=dict(reply["function"], arguments=""))
                    chunk({"role": "assistant", "tool_calls": [call]})
                    chunk({"tool_calls": [{"index": 0, "function": {"arguments": arguments}}]})
                else:
                    chunk({"role": "assistant"})
                    for i in range(0, len(reply), 6):
                        chunk({"content": reply[i:i + 6]})
                        time.sleep(0.02)
                    if reply.startswith("回访计划已准备好"):
                        model.review.wait(25)
                    if reply.startswith("正在展开检查项"):
                        model.closed.wait(30)
                chunk({}, finish)
                self.wfile.write(b"data: [DONE]\n\n")
            except (BrokenPipeError, ConnectionResetError):
                # Cancelling a streamed turn closes the gateway's provider connection.
                return

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        model = Model(server.server_port)
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield model
        finally:
            model.closed.set()
            model.review.set()
            server.shutdown()
            thread.join()
