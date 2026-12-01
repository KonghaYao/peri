#!/usr/bin/env python3
"""本地自检用的假 OpenAI 上游，不是生产上游。

只实现网关自检需要的最小面：
- GET  /v1/models            固定返回 mock-model
- POST /v1/chat/completions  非流式 JSON 或 stream=true 的 SSE

内容固定为 "mock reply"，不校验 Authorization，也不访问任何外部服务。
只在 `docker compose --profile tools` 的 mock-upstream 服务里运行。
"""

from __future__ import annotations

import json
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

BIND_HOST = "0.0.0.0"
BIND_PORT = 9099
MODEL_ID = "mock-model"
REPLY = "mock reply"


def completion_payload() -> dict:
    return {
        "id": "chatcmpl-mock",
        "object": "chat.completion",
        "created": int(time.time()),
        "model": MODEL_ID,
        "choices": [
            {
                "index": 0,
                "message": {"role": "assistant", "content": REPLY},
                "finish_reason": "stop",
            }
        ],
        "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7},
    }


class MockHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, format: str, *args: object) -> None:
        # 关掉默认的访问日志，统一由 _log 打一行可辨识的 stdout 记录。
        return

    def _log(self, stream: bool | None = None) -> None:
        suffix = "" if stream is None else f" stream={str(stream).lower()}"
        print(f"{self.command} {self.path}{suffix}", flush=True)

    def _send_json(self, status: int, payload: dict) -> None:
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:
        self._log()
        if self.path == "/v1/models":
            self._send_json(
                200,
                {
                    "object": "list",
                    "data": [{"id": MODEL_ID, "object": "model"}],
                },
            )
            return
        self._send_json(404, {"error": {"message": "not found", "type": "mock"}})

    def do_POST(self) -> None:
        if self.path != "/v1/chat/completions":
            self._log()
            self._send_json(404, {"error": {"message": "not found", "type": "mock"}})
            return

        try:
            length = int(self.headers.get("Content-Length") or "0")
            raw = self.rfile.read(length) if length else b"{}"
            request = json.loads(raw or b"{}")
        except ValueError:
            self._log()
            self._send_json(400, {"error": {"message": "invalid json", "type": "mock"}})
            return

        stream = bool(request.get("stream"))
        self._log(stream)
        if not stream:
            self._send_json(200, completion_payload())
            return

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        # 流式响应没有 Content-Length，显式关闭连接，客户端读到 EOF 即结束。
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True

        created = int(time.time())
        base = {
            "id": "chatcmpl-mock",
            "object": "chat.completion.chunk",
            "created": created,
            "model": MODEL_ID,
        }
        chunks = [
            {
                **base,
                "choices": [
                    {"index": 0, "delta": {"role": "assistant"}, "finish_reason": None}
                ],
            },
            {
                **base,
                "choices": [
                    {"index": 0, "delta": {"content": REPLY}, "finish_reason": None}
                ],
            },
            {
                **base,
                "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
            },
        ]
        for chunk in chunks:
            self.wfile.write(f"data: {json.dumps(chunk, ensure_ascii=False)}\n\n".encode())
            self.wfile.flush()
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


def main() -> int:
    server = ThreadingHTTPServer((BIND_HOST, BIND_PORT), MockHandler)
    print(f"mock-upstream listening on {BIND_HOST}:{BIND_PORT}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
