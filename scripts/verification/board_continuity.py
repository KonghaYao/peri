#!/usr/bin/env python3
"""Run python3 scripts/verification/board_continuity.py /path/to/peri /path/to/vb.

The actual ACP host, worker loop, model adapter, session store and vb MCP
transport run locally in a disposable home. Only the model is scripted.
Coordinator actions go through a second vb peer on the same project Board.
The default test exercises workspace Read with the normal permission policy.
Use --board-read to test native task-scoped Board reads with session-level
bypass in the disposable environment. The scripted endpoint only emits reads.
"""

import argparse
import http.server
import json
import os
import queue
import sqlite3
import subprocess
import tempfile
import threading
import time
import uuid
from collections import deque
from contextlib import closing, contextmanager
from pathlib import Path

CLIENT = {"name": "board-continuity", "version": "1"}
READ = "mcp__board__read"
WORK = "Echo the supplied Notes cases from the current fixture."
REVIEW = "Review the echo for non-empty and empty Notes independently."


class Model:
    """Check the actual provider requests before allowing a successful retry."""

    def __init__(self, root, board_read):
        self.fixture = root / "work/Notes.txt"
        self.board_read = board_read
        self.note = "note=" + uuid.uuid4().hex
        self.empty = "empty=" + uuid.uuid4().hex
        self.omitted = "outside-excerpt-" + uuid.uuid4().hex
        self.failure = "FAILED: missing fixture " + uuid.uuid4().hex
        self.defect = "BLOCKED: missing empty Notes case " + uuid.uuid4().hex
        self.evidence = self.note + "\n" + self.empty + "\n" + "笔记📝" * 2600 + " END"
        self.turns = [
            (WORK, self.failure),
            (WORK, self.note),
            (REVIEW, self.defect),
            (WORK, self.evidence),
            (REVIEW, "PASS empty Notes case verified."),
        ]
        self.markers = [uuid.uuid4().hex for _ in self.turns]
        self.calls = ["call_" + uuid.uuid4().hex for _ in self.turns]
        self.requests = 0
        self.error = None

    def answer(self, payload):
        turn, after_read = divmod(self.requests, 2)
        task, answer = self.turns[turn]
        messages = payload["messages"]
        tools = [t["function"]["name"] for t in payload["tools"]]
        assert READ in tools, ("missing Board tool", tools)
        if task == REVIEW:
            assert {"Edit", "Write", "Bash"}.isdisjoint(tools), tools
        latest = json.dumps(next(m for m in reversed(messages) if m["role"] == "user"))
        assert task in latest, (turn, latest)
        if turn == 1:
            assert self.failure in latest, "retry prompt lost failure reason"
            assert self.note in latest, "retry prompt lost new thread reply"
            assert self.omitted not in latest, "thread excerpt exceeded reply or length bound"
        if turn == 3:
            assert self.defect in latest, "revision prompt lost review feedback"
        if turn in (3, 4):
            assert self.empty in latest, "missing revised thread evidence"

        # The assistant sends one secret with its read call. It never appears
        # in the assignment, final answer, public thread, or tool result.
        for i, marker in enumerate(self.markers):
            roles = [m["role"] for m in messages if marker in json.dumps(m)]
            expected = i < turn + after_read and self.turns[i][0] == task
            assert roles == (["assistant"] if expected else []), (turn, i, roles)
            calls = [m["role"] for m in messages if self.calls[i] in json.dumps(m)]
            assert calls == (["assistant", "tool"] if expected else []), (turn, i, calls)
        self.requests += 1
        if after_read:
            result = messages[-1]
            body = json.dumps(result, ensure_ascii=False)
            expected = task if self.board_read else "Notes fixtures"
            assert result["role"] == "tool" and expected in body, body[:500]
            assert (self.note in body) == (turn > 0), "missing or stale Notes fixture"
            assert (self.empty in body) == (turn >= 3), "missing or stale empty Notes case"
            return {"content": answer}
        name = READ if self.board_read else "Read"
        arguments = {} if self.board_read else {"file_path": str(self.fixture)}
        assert name in tools, tools
        return {"content": self.markers[turn], "tool_calls": [{
            "index": 0, "id": self.calls[turn], "type": "function",
            "function": {"name": name, "arguments": json.dumps(arguments)},
        }]}


@contextmanager
def endpoint(model):
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            try:
                payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                delta = model.answer(payload)
            except Exception as exc:
                model.error = model.error or exc
                self.send_error(400, "unexpected model request")
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            finish = "tool_calls" if "tool_calls" in delta else "stop"
            for body, stop in [({"role": "assistant", **delta}, None), ({}, finish)]:
                frame = {
                    "id": "chatcmpl-local", "object": "chat.completion.chunk",
                    "created": int(time.time()), "model": "stub-model",
                    "choices": [{"index": 0, "delta": body, "finish_reason": stop}],
                }
                self.wfile.write(f"data: {json.dumps(frame)}\n\n".encode())
            self.wfile.write(b"data: [DONE]\n\n")

    with http.server.HTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/v1"
        finally:
            server.shutdown()
            thread.join()


@contextmanager
def peer(root, vb, args):
    env = {"HOME": str(root / "home"), "PATH": os.environ["PATH"],
           "TMPDIR": str(root), "PERI_BOARD_BIN": str(vb)}
    with subprocess.Popen(args, env=env, cwd=root / "work", stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as child:
        replies = queue.Queue()
        errors = deque(maxlen=30)

        def read():
            for line in child.stdout:
                replies.put(line)
            replies.put(None)

        threading.Thread(target=read, daemon=True).start()
        threading.Thread(target=errors.extend, args=(child.stderr,), daemon=True).start()
        seq = 0

        def call(method, params=None, notify=False):
            nonlocal seq
            seq += 1
            msg = {"jsonrpc": "2.0", "method": method}
            if params is not None:
                msg["params"] = params
            if not notify:
                msg["id"] = seq
            print(json.dumps(msg), file=child.stdin, flush=True)
            deadline = time.monotonic() + 30
            while not notify:
                line = replies.get(timeout=max(0, deadline - time.monotonic()))
                assert line, f"{args[0]} closed during {method}"
                reply = json.loads(line)
                if "id" not in reply:
                    continue
                assert reply["id"] == seq and "result" in reply, reply
                return reply["result"]

        try:
            yield call
            child.stdin.close()
            assert child.wait(timeout=15) == 0, args
        except BaseException:
            child.kill()
            print("".join(errors)[-2500:])
            raise


@contextmanager
def host(root, peri, vb, board_read, sid=None):
    workspace = str(root / "work")
    args = [peri, "--config-file", root / "settings.json", "--db-path",
            root / "sessions.sqlite", "acp", "--cwd", workspace]
    with peer(root, vb, args) as call:
        call("initialize", {"protocolVersion": 2, "info": CLIENT})
        if sid is None:
            sid = call("session/new", {"cwd": workspace})["sessionId"]
        else:
            call("session/resume", {"sessionId": sid, "cwd": workspace})
        if board_read:
            call("session/set_config_option", {"sessionId": sid, "configId": "mode",
                                               "type": "id", "value": "bypass"})
        yield sid
        call("session/close", {"sessionId": sid})


@contextmanager
def board(root, vb, project):
    with peer(root, vb, [vb, "mcp", "--stdio", "--dir", project, "--profile", "peri"]) as call:
        info = call("initialize", {"protocolVersion": "2025-11-25", "capabilities": {},
                                   "clientInfo": CLIENT})
        assert info["serverInfo"]["name"] == "rs-board"
        call("notifications/initialized", notify=True)

        def tool(name, expected_error=None, **args):
            result = call("tools/call", {"name": name, "arguments": args})
            if expected_error:
                assert result["isError"] and result["structuredContent"]["code"] == expected_error
            else:
                assert not result["isError"], result
            return result["structuredContent"]

        yield tool


def settle(tool, model, project, task_id, epoch, state):
    deadline = time.monotonic() + 45
    while True:
        if model.error:
            raise model.error
        thread = tool("read", id=task_id, limit=20)
        task = thread["message"]["task"]
        if task["state"] in ("failed", "completed", "blocked") and task["epoch"] >= epoch:
            break
        assert time.monotonic() < deadline, (task, model.requests)
        time.sleep(0.15)
    if model.error:
        raise model.error
    assert (task["state"], task["epoch"]) == (state, epoch), task
    assert all(m not in json.dumps(thread) for m in model.markers), "leaked private history"
    binding = json.loads((project / "workers" / f"{task_id}.json").read_text())
    assert binding["epoch"] == epoch and binding["initialized"], binding
    sid = binding["thread_id"]
    print(f"task={task_id} epoch={epoch} {state} session={sid} "
          f"prior assistant/tool pairs verified={epoch-1}", flush=True)
    return sid, thread


def run(root, peri, vb, model):
    model.fixture.write_text("Notes fixtures\n")
    with host(root, peri, vb, model.board_read) as owner:
        project, = (root / "home/.peri/boards").iterdir()
        with board(root, vb, project) as tool:
            work = tool("task_create", channel="work", text=WORK, assignee="peri")["task"]["id"]
            worker, initial = settle(tool, model, project, work, 1, "failed")
            assert initial["message"]["task"]["reason"] == model.failure

    # The ACP process and both vb peers have exited. Reuse only disk state.
    with host(root, peri, vb, model.board_read, owner), board(root, vb, project) as tool:
        model.fixture.write_text(f"Notes fixtures\n{model.note}\n")
        # Only the five newest replies, each cropped, belong in the next user prompt.
        tool("reply", re=work, text=model.omitted, id="old")
        tool("reply", re=work, text="x" * 1300 + model.omitted, id="long")
        for index in range(3):
            tool("reply", re=work, text=f"Progress {index}", id=f"progress-{index}")
        tool("reply", re=work, text=model.note, id="note")
        tool("task_update", id=work, action="reopen")
        retried, provisional = settle(tool, model, project, work, 2, "completed")
        body = provisional["message"]["task"]["result"]
        assert retried == worker and body == model.note
        review = tool("task_create", channel="work", text=REVIEW + "\n" + body, assignee="peri",
                      labels={"kind": "review"}, needs=[work])["task"]["id"]
        reviewer, blocked = settle(tool, model, project, review, 1, "blocked")
        assert reviewer != worker
        reason = blocked["message"]["task"]["blocked"]["reason"]
        assert reason == model.defect

    # A fresh coordinator accepts the review. A stale rejection must be inert.
    with host(root, peri, vb, model.board_read) as new_owner, board(root, vb, project) as tool:
        assert new_owner != owner
        tool("task_update", id=work, action="revise", epoch=1, reason="stale review",
             expected_error="stale_epoch")
        model.fixture.write_text(f"Notes fixtures\n{model.note}\n{model.empty}\n")
        tool("reply", re=work, text=model.empty, id="empty")
        tool("task_update", id=work, action="revise", epoch=2, reason=reason)
        revised, evidence = settle(tool, model, project, work, 3, "completed")
        assert revised == worker
        parts = [r["text"].split("\n", 1)[1] for r in evidence["replies"]
                 if r["text"].startswith("Attempt 3 · part ")]
        assert len(parts) == 2 and "".join(parts) == model.evidence
        tool("reply", re=review, text="\n".join(parts[0].splitlines()[:2]), id="revision")
        tool("task_update", id=review, action="unblock")
        checked, passed = settle(tool, model, project, review, 2, "completed")
        assert checked == reviewer and passed["message"]["task"]["result"].startswith("PASS ")
    assert model.requests == 2 * len(model.turns) and not model.error
    db = (root / "sessions.sqlite").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(db, uri=True)) as conn:
        rows = conn.execute("SELECT id, title, parent_thread_id, work_state FROM threads "
                            "WHERE hidden = 1").fetchall()
        assert sorted(rows) == sorted([
            (worker, f"workflow:board:task:{work}", owner, "idle"),
            (reviewer, f"workflow:board:task:{review}", owner, "idle"),
        ]), rows
    print("PASS two cold restarts, private assistant context, independent review and evidence")


def main():
    if not __debug__:
        raise RuntimeError("Run without -O so assertions are enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("peri", type=Path)
    parser.add_argument("vb", type=Path)
    parser.add_argument("--board-read", action="store_true",
                        help="enable session bypass only inside the isolated Board read fixture")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        model = Model(root, args.board_read)
        (root / "home").mkdir()
        (root / "work/.peri").mkdir(parents=True)
        config = {"betas": {"coordinator-v1": True}}
        (root / "work/.peri/settings.json").write_text(json.dumps({"config": config}))
        with endpoint(model) as url:
            (root / "settings.json").write_text(json.dumps({"config": {
                **config, "active_alias": "sonnet",
                "providers": [{"id": "stub", "type": "openai", "apiKey": "fixture", "baseUrl": url}],
                "profiles": {"sonnet": {"provider": "stub", "model": "stub-model"}},
            }}))
            run(root, args.peri.resolve(), args.vb.resolve(), model)


if __name__ == "__main__":
    main()
