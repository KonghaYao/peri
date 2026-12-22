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
from contextlib import ExitStack, closing, contextmanager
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
        self.defect = "FAIL missing empty Notes case " + uuid.uuid4().hex
        self.evidence = self.note + "\n" + self.empty + "\n" + "笔记📝" * 2600 + " END"
        self.turns = [
            (WORK, self.failure),
            (WORK, self.note),
            (REVIEW, self.defect + " details" * 200),
            (WORK, self.evidence),
            (REVIEW, "PASS empty Notes case verified." + " details" * 200),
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
        if task == REVIEW:
            assert "Completed prerequisites" in latest and self.note in latest
            if turn == 4:
                assert " END" in latest, "reviewer lost the last evidence chunk"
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
            if task == REVIEW and self.board_read:
                assert self.note not in body, "review thread should not contain a copied draft"
            else:
                # On revision the original note is outside the latest Board page.
                # It must still be available from this worker's own prior read.
                if self.board_read and turn == 3:
                    assert self.note not in body
                    assert any(m["role"] == "tool" and self.note in json.dumps(m)
                               for m in messages[:-1]), "cold worker lost the original note"
                else:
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

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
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
        review = tool("task_create", channel="work", text=REVIEW, assignee="peri",
                      labels={"kind": "review"}, needs=[work])["task"]["id"]
        reviewer, blocked = settle(tool, model, project, review, 1, "blocked")
        assert reviewer != worker
        reason = blocked["message"]["task"]["blocked"]["reason"]
        assert reason.startswith(model.defect) and "sha256:" in reason

    # A fresh coordinator accepts the review. A stale rejection must be inert.
    with host(root, peri, vb, model.board_read) as new_owner, board(root, vb, project) as tool:
        assert new_owner != owner
        tool("task_update", id=work, action="revise", epoch=1, reason="stale review",
             expected_error="stale_epoch")
        model.fixture.write_text(f"Notes fixtures\n{model.note}\n{model.empty}\n")
        # This is longer than a full bounded scan (32 x 8) from the root.
        for index in range(260):
            tool("reply", re=work, text=f"Old note {index}", id=f"archive-{index}")
        tool("reply", re=work, text=model.empty, id="empty")
        tool("task_update", id=work, action="revise", epoch=2, reason=reason)
        revised, evidence = settle(tool, model, project, work, 3, "completed")
        assert revised == worker
        parts = [r["text"].split("\n", 1)[1] for r in evidence["replies"]
                 if r["text"].startswith("Attempt 3 · part ")]
        assert len(parts) == 2 and "".join(parts) == model.evidence
        # No relay of implementation evidence. Review receives only the needs edge.
        tool("task_update", id=review, action="unblock")
        checked, passed = settle(tool, model, project, review, 2, "completed")
        assert checked == reviewer and passed["message"]["task"]["result"].startswith("PASS ")
        assert "sha256:" in passed["message"]["task"]["result"]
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


def check_resources(root, peri, vb, model):
    """Hold one model request open while other ACP processes claim work."""
    names = ("FIRST-WRITER", "SECOND-WRITER", "OTHER-RESOURCE")
    entered = {name: threading.Event() for name in names}
    release = threading.Event()

    def answer(payload):
        latest = next(m for m in reversed(payload["messages"]) if m["role"] == "user")
        name, = [n for n in names if n in json.dumps(latest)]
        entered[name].set()
        if name == names[0]:
            assert release.wait(45), "first worker timed out"
        if name == names[1]:
            assert release.is_set(), "concurrent writers"
        return {"content": "done " + name}

    model.answer = answer
    with ExitStack() as stack:
        for _ in names:
            stack.enter_context(host(root, peri, vb, False))
        project, = (root / "home/.peri/boards").iterdir()
        tool = stack.enter_context(board(root, vb, project))
        ids = []
        try:
            for name, resource in zip(names, ("repo", "repo", "other")):
                result = tool("task_create", channel="work", text=name, assignee="peri",
                              labels={"resource": resource})
                ids.append(result["task"]["id"])
                if name != names[1]:
                    assert entered[name].wait(15), (name, model.error)
            settle(tool, model, project, ids[2], 1, "completed")
            # Prove the two writers were both scheduled by distinct hosts.
            for task_id in ids[:2]:
                assert tool("read", id=task_id)["message"]["task"]["state"] == "claimed"
            assert not entered[names[1]].wait(0.5), "second worker entered too early"
        finally:
            release.set()
        for task_id in ids[:2]:
            settle(tool, model, project, task_id, 1, "completed")
        assert entered[names[1]].is_set()
    print("PASS shared resource serialized across hosts, other resource completed independently")


def check_session_concurrency(root, peri, vb, model):
    """One ACP session claims several tasks and runs independent ones together."""
    names = ("REPO-FIRST", "REPO-SECOND", "OTHER-RESOURCE")
    entered = {name: threading.Event() for name in names}
    any_repo = threading.Event()
    second_repo = threading.Event()
    release = threading.Event()
    lock = threading.Lock()
    repo_order = []

    def answer(payload):
        latest = next(m for m in reversed(payload["messages"]) if m["role"] == "user")
        name, = [n for n in names if n in json.dumps(latest)]
        entered[name].set()
        if name == "OTHER-RESOURCE":
            assert release.wait(45), "independent task timed out"
        else:
            with lock:
                repo_order.append(name)
                order = len(repo_order)
            if order == 1:
                any_repo.set()
                assert release.wait(45), "first resource task timed out"
            else:
                second_repo.set()
        return {"content": "done " + name}

    model.answer = answer
    with ExitStack() as stack:
        stack.enter_context(host(root, peri, vb, False))
        project, = (root / "home/.peri/boards").iterdir()
        tool = stack.enter_context(board(root, vb, project))
        ids = []
        try:
            for name, resource in zip(names, ("repo-session", "repo-session", "other-session")):
                ids.append(tool("task_create", channel="work", text=name, assignee="peri",
                                labels={"resource": resource})["task"]["id"])
            assert any_repo.wait(15), "no resource task started"
            assert entered["OTHER-RESOURCE"].wait(15), "independent task did not run concurrently"
            assert not second_repo.wait(0.5), "same-resource tasks overlapped"
            for task_id in ids:
                assert tool("read", id=task_id)["message"]["task"]["state"] == "claimed"
        finally:
            release.set()
        assert second_repo.wait(15), "second resource task did not start after release"
        for task_id in ids:
            settle(tool, model, project, task_id, 1, "completed")
    print("PASS one session ran independent tasks together and serialized shared resource")


def check_invalid_evidence(root, peri, vb, model):
    """Seed native settlements while no host is consuming tasks."""
    def never(_):
        raise AssertionError("invalid dependency reached the model")

    model.answer = never
    with host(root, peri, vb, False):
        project, = (root / "home/.peri/boards").iterdir()

    def pointer(parts, epoch=1):
        return f"Full evidence in {parts} thread replies for attempt {epoch}."

    forged = f"preview…\n{pointer(1)}\nsha256:" + "0" * 64
    cases = [
        ("review", "FAIL rejected", [], "no usable result"),
        ("review", "PASS ", [], "no usable result"),
        ("impl", pointer(2), [(1, "partial")], "incomplete evidence"),
        ("impl", pointer(1, 2), [(1, "past")], "wrong attempt"),
        ("impl", forged, [(1, "tampered")], "digest mismatch"),
        ("impl", pointer(2), [(2, "last"), (1, "first")], "modified evidence"),
        ("impl", pointer(11), [(i, "x" * 9700) for i in range(1, 12)], "96 KiB"),
    ]
    with board(root, vb, project) as tool:
        pending = []
        for i, (kind, result, replies, expected) in enumerate(cases):
            work = tool("task_create", channel="work", text=f"external result {i}",
                        labels={"kind": kind})["task"]["id"]
            held = tool("task_claim", id=work, leaseSeconds=120)
            for part, text in replies:
                tool("reply", re=work, text=f"Attempt 1 · part {part}\n{text}")
            tool("task_complete", proof=held["proof"], result=result)
            dependent = tool("task_create", channel="work", text=REVIEW, assignee="peri",
                             labels={"kind": "review"}, needs=[work])["task"]["id"]
            pending.append((dependent, expected))

        with host(root, peri, vb, False):
            deadline = time.monotonic() + 50
            for task_id, expected in pending:
                while True:
                    task = tool("read", id=task_id)["message"]["task"]
                    if model.error:
                        raise model.error
                    if task["state"] == "blocked":
                        assert expected in task["blocked"]["reason"], task
                        assert not (project / "workers" / f"{task_id}.json").exists()
                        print(f"PASS dependency rejected before dispatch: {expected}")
                        break
                    assert time.monotonic() < deadline, task
                    time.sleep(0.1)


def main():
    if not __debug__:
        raise RuntimeError("Run without -O so assertions are enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("peri", type=Path)
    parser.add_argument("vb", type=Path)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--check-resources", action="store_true",
                       help="test concurrent claims from three ACP processes")
    modes.add_argument("--check-session-concurrency", action="store_true",
                       help="test concurrent claims and execution within one ACP session")
    modes.add_argument("--check-invalid-evidence", action="store_true",
                       help="check rejection of invalid or oversized dependencies")
    modes.add_argument("--board-read", action="store_true",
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
            scenario = run
            if args.check_resources:
                scenario = check_resources
            if args.check_session_concurrency:
                scenario = check_session_concurrency
            if args.check_invalid_evidence:
                scenario = check_invalid_evidence
            scenario(root, args.peri.resolve(), args.vb.resolve(), model)


if __name__ == "__main__":
    main()
