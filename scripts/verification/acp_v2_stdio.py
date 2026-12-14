#!/usr/bin/env python3
"""Independent ACP v2 stdio wire client with schema checks and a loopback model.

Usage: python3 scripts/verification/acp_v2_stdio.py target/debug/peri PATH/schema/v2/schema.json
Requires Python jsonschema and Node.js. Does not call an external model.
"""

import argparse
import collections
import contextlib
import json
import os
from pathlib import Path
import queue
import shlex
import socket
import subprocess
import tempfile
import threading
import time
import urllib.request

from jsonschema import Draft202012Validator


CLIENT = {"name": "peri-independent-stdio-probe", "version": "1"}


class Peer:
    def __init__(self, binary, root, schema, *, initialize=True, permission="bypass"):
        self.schema = schema
        self.seq = 0
        self.sid = None
        self.frames = []
        self.mail = queue.Queue()
        self.stderr_tail = collections.deque(maxlen=200)
        env = dict(os.environ, HOME=str(root / "home"))
        self.agent = subprocess.Popen(
            [str(binary), "--config-file", str(root / "settings.json"),
             "--db-path", str(root / "sessions.sqlite"), "--permission-mode", permission,
             "acp", "--cwd", str(root)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, env=env, cwd=root,
        )
        threading.Thread(target=self.read, daemon=True).start()
        # Drain stderr while the agent runs; a full pipe would otherwise block it.
        threading.Thread(target=self.read_stderr, daemon=True).start()
        try:
            if initialize:
                self.initialize()
        except BaseException:
            # `lifecycle` only tracks successfully constructed peers; reap the
            # child here so a silent initialize keeps no orphan.
            if self.agent.poll() is None:
                self.agent.kill()
            self.agent.wait()
            raise

    def initialize(self):
        result = self.call("initialize", {"protocolVersion": 2, "info": CLIENT}, "InitializeResponse")
        assert result["protocolVersion"] == 2, result
        assert "agentCapabilities" not in result, result

    @property
    def stderr_text(self):
        return "".join(self.stderr_tail)[-2000:]

    def read(self):
        for line in self.agent.stdout:
            self.mail.put(line)
        self.mail.put(None)

    def read_stderr(self):
        for line in self.agent.stderr:
            self.stderr_tail.append(line)

    def check(self, definition, obj):
        if definition:
            definitions = self.schema["$defs"]
            assert definition in definitions, f"Missing ACP schema definition: {definition}"
            errors = Draft202012Validator({
                "$defs": definitions, "$ref": "#/$defs/" + definition
            }).iter_errors(obj)
            first = next(errors, None)
            assert first is None, f"{definition}: {first.message if first else ''}"

    def send(self, payload):
        self.agent.stdin.write(json.dumps({"jsonrpc": "2.0", **payload}) + "\n")
        self.agent.stdin.flush()

    def request(self, method, params):
        self.seq += 1
        self.send({"id": self.seq, "method": method, "params": params})
        return self.seq

    def until(self, predicate, timeout=25, after=0):
        due = time.monotonic() + timeout
        for index in range(after, len(self.frames)):
            frame = self.frames[index]
            if predicate(frame):
                return frame
        while time.monotonic() < due:
            try:
                line = self.mail.get(timeout=max(0, due - time.monotonic()))
            except queue.Empty:
                break
            if line is None:
                raise AssertionError("Agent EOF: " + self.stderr_text)
            frame = json.loads(line)
            self.frames.append(frame)
            if frame.get("method") == "session/update":
                self.check("UpdateSessionNotification", frame["params"])
            if predicate(frame):
                return frame
        raise AssertionError(f"No matching frame; most recent frames: {self.frames[-12:]}")

    def response(self, rid, definition=None):
        frame = self.until(lambda f: f.get("id") == rid and "method" not in f)
        if "result" in frame:
            self.check(definition, frame["result"])
        return frame

    def call(self, method, params, definition=None):
        frame = self.response(self.request(method, params), definition)
        assert "result" in frame, frame
        return frame["result"]

    def update(self, after, name, **expected):
        return self.until(lambda f: f in self.frames[after:]
                          and f.get("method") == "session/update"
                          and f["params"]["sessionId"] == self.sid
                          and f["params"]["update"].get("sessionUpdate") == name
                          and all(f["params"]["update"].get(k) == v for k, v in expected.items()))

    def idle(self, after, reason="end_turn"):
        return self.update(after, "state_update", state="idle", stopReason=reason)

    def close(self):
        if self.agent.poll() is None:
            self.agent.stdin.close()
            try:
                self.agent.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.agent.kill()
                self.agent.wait()
                raise
        assert self.agent.returncode == 0, self.stderr_text


def prompt(sid, text, key=None):
    result = {"sessionId": sid, "prompt": [{"type": "text", "text": text}]}
    if key:
        result["idempotencyKey"] = key
    return result


def page_through(peer, limit, cwd, cursor=None, max_pages=1000):
    """Walk `session/list` until it terminates.

    The server controls `nextCursor`; a repeated cursor or an unbounded page
    count would otherwise make this loop run forever (each response resets the
    per-call timeout). Both are treated as protocol failures here.
    """
    ids = []
    seen = set()
    pages = 0
    while True:
        params = {"cwd": cwd, "limit": limit}
        if cursor:
            params["cursor"] = cursor
        page = peer.call("session/list", params, "ListSessionsResponse")
        assert len(page["sessions"]) <= limit, page
        ids += [entry["sessionId"] for entry in page["sessions"]]
        cursor = page.get("nextCursor")
        if not cursor:
            return ids
        assert cursor not in seen, f"session/list repeated a cursor: {cursor}"
        seen.add(cursor)
        pages += 1
        assert pages <= max_pages, f"session/list did not terminate after {pages} pages"


def lifecycle(binary, root, schema):
    peers = []
    try:
        peer = Peer(binary, root, schema, initialize=False)
        peers.append(peer)
        first = peer.response(peer.request("session/new", {"cwd": str(root)}))["error"]
        assert first["code"] == -32600, first
        # A rejected handshake must never unlock the session methods.
        for invalid in (
            {"protocolVersion": 0, "info": CLIENT},
            {"protocolVersion": 1},
            {"protocolVersion": 1, "info": CLIENT},
            {"info": CLIENT},
            {"protocolVersion": "2", "info": CLIENT},
            {"protocolVersion": 2, "info": CLIENT, "clientCapabilities": {}},
            {"protocolVersion": 2, "info": CLIENT, "clientInfo": CLIENT},
        ):
            refused = peer.response(peer.request("initialize", invalid))["error"]
            if invalid.get("protocolVersion") in (0, 1):
                assert refused["code"] == -32022, (invalid, refused)
                peer.check("UnsupportedProtocolVersionErrorData", refused["data"])
                assert refused["data"] == {"requested": invalid["protocolVersion"], "supported": [2]}, refused
            else:
                assert refused["code"] == -32602, (invalid, refused)
            blocked = peer.response(peer.request("session/new", {"cwd": str(root)}))["error"]
            assert blocked["code"] == -32600, blocked
        peer.initialize()
        # Repeating initialize is allowed before the first other request.
        # A failed repeat leaves the last successful negotiation in effect.
        peer.initialize()
        assert peer.response(peer.request("initialize", {"protocolVersion": 2}))["error"]["code"] == -32602
        assert peer.response(peer.request("initialize", {"protocolVersion": 65536, "info": CLIENT}))["error"]["code"] == -32602
        sid = peer.sid = peer.call("session/new", {"cwd": str(root)}, "NewSessionResponse")["sessionId"]
        assert peer.response(peer.request("initialize", {"protocolVersion": 2, "info": CLIENT}))["error"]["code"] == -32600
        # Removed methods and internal host calls are not client entry points.
        for method, params in (
            ("session/load", {"sessionId": sid, "cwd": str(root), "mcpServers": []}),
            ("session/set_mode", {"sessionId": sid, "modeId": "bypass"}),
            ("session/set_model", {"sessionId": sid, "modelId": "sonnet"}),
            ("authenticate", {"methodId": "terminal"}),
            ("_peri/stdio-v2/session-list", {}),
            ("_peri/stdio-v2/input", {}),
            ("_peri/stdio-v2/config", {}),
        ):
            denied = peer.response(peer.request(method, params))["error"]
            assert denied["code"] == -32601, (method, denied)
        print("PASS v2 only: rejected invalid and missing versions, pre-init calls, "
              "removed and internal methods")
        # v2 addresses every session by id, so one connection may hold several.
        other = peer.call("session/new", {"cwd": str(root)}, "NewSessionResponse")["sessionId"]
        assert other != sid
        # A missing stored session names itself just like an unattached prompt.
        missing_id = "00000000-0000-7000-8000-000000000000"
        unknown = peer.response(peer.request("session/resume", {
            "sessionId": missing_id, "cwd": str(root)
        }))["error"]
        assert unknown["code"] == -32002 and unknown["data"]["sessionId"] == missing_id, unknown
        peer.check("SessionNotFoundErrorData", unknown["data"])
        # cwd is a required absolute path; the agent advertises neither extra
        # roots nor system prompts.
        assert peer.response(peer.request("session/new", {}))["error"]["code"] == -32602
        assert peer.response(peer.request("session/new", {"cwd": "relative"}))["error"]["code"] == -32602
        assert peer.response(peer.request("session/new", {
            "cwd": str(root), "additionalDirectories": [str(root)]
        }))["error"]["code"] == -32602
        # A v2 setup must not forward the host's overloaded `-32010`: an
        # absolute but unusable cwd is Invalid params with the host's
        # diagnostic message. If the host message changes, update this branch
        # explicitly (it asserts the shape, not only the code).
        unavailable_cwd = peer.response(peer.request("session/new", {
            "cwd": str(root / "no-such-directory")
        }))["error"]
        assert unavailable_cwd["code"] == -32602, unavailable_cwd
        assert unavailable_cwd["code"] != -32010, unavailable_cwd
        assert "workspace location is unavailable" in unavailable_cwd["message"], unavailable_cwd
        # Per-object cancellation is never advertised.
        assert peer.response(peer.request("terminal/cancel", {
            "sessionId": sid, "terminalId": "t"
        }))["error"]["code"] == -32602
        assert peer.response(peer.request("tool_call/cancel", {
            "sessionId": sid, "toolCallId": "t"
        }))["error"]["code"] == -32602
        assert peer.response(peer.request("auth/login", {}))["error"]["code"] == -32601
        # An unknown session names itself in the error data.
        ghost = "00000000-0000-7000-8000-000000000001"
        missing = peer.response(peer.request("session/prompt", prompt(ghost, "ghost")))["error"]
        assert missing["code"] == -32002 and missing["data"]["sessionId"] == ghost, missing
        # Idempotency keys are 1..255 characters, not bytes.
        assert peer.response(peer.request("session/prompt", prompt(sid, "Too long", "k" * 256)))["error"]["code"] == -32602
        print("PASS v2 initialize repeat/version bounds, multi-session admission, "
              "setup/error-code shapes, prompt key bounds")
        # Cross-session routing: a turn on the second session stays on it.
        start = len(peer.frames)
        assert "result" in peer.response(peer.request("session/prompt", prompt(other, "Second session turn")),
                                        "PromptResponse")
        peer.until(lambda f: f in peer.frames[start:]
                   and f.get("method") == "session/update"
                   and f["params"]["sessionId"] == other
                   and f["params"]["update"].get("sessionUpdate") == "state_update"
                   and f["params"]["update"].get("state") == "idle")
        # Turns of two sessions must genuinely overlap: the host serializes per
        # session, not per connection. Both prompts are written before either is
        # awaited, and A's tool directive holds its turn open (the stub's `hold`
        # command), so B has to report `running` while A is still active. The
        # held tool needs the bypass policy; the default policy would park the
        # turn on an approval the probe never answers. Frames are located from
        # `start` by position: a value search would find the earlier `running`
        # frame of the previous turn and could accept a serialized
        # implementation.
        peer.call("session/set_config_option", {
            "sessionId": sid, "configId": "mode", "type": "id", "value": "bypass"
        }, "SetSessionConfigOptionResponse")
        start = len(peer.frames)
        first = peer.request("session/prompt", prompt(sid, "Concurrent turn A [[tool:hold]]"))
        second = peer.request("session/prompt", prompt(other, "Concurrent turn B"))

        def running(target):
            return peer.until(
                lambda f: f.get("method") == "session/update"
                          and f["params"]["sessionId"] == target
                          and f["params"]["update"].get("sessionUpdate") == "state_update"
                          and f["params"]["update"].get("state") == "running",
                after=start)

        def idle(target):
            return peer.until(
                lambda f: f.get("method") == "session/update"
                          and f["params"]["sessionId"] == target
                          and f["params"]["update"].get("sessionUpdate") == "state_update"
                          and f["params"]["update"].get("state") == "idle",
                after=start)

        def position(frame):
            for index in range(start, len(peer.frames)):
                if peer.frames[index] is frame:
                    return index
            raise AssertionError(f"frame not observed after `start`: {frame}")

        running_a = running(sid)
        running_b = running(other)
        # Prompt ACKs are delivery acknowledgements, not turn boundaries: a
        # session can be acknowledged while its turn (and the other session's
        # turn) is still running. Consume them without using their position.
        peer.response(first, "PromptResponse")
        peer.response(second, "PromptResponse")
        for target in (sid, other):
            idle(target)
        first_idle = min(index for index in range(start, len(peer.frames))
                         if peer.frames[index].get("method") == "session/update"
                         and peer.frames[index]["params"]["sessionId"] in (sid, other)
                         and peer.frames[index]["params"]["update"].get("sessionUpdate") == "state_update"
                         and peer.frames[index]["params"]["update"].get("state") == "idle")
        for target, frame in ((sid, running_a), (other, running_b)):
            assert position(frame) < first_idle, (
                f"turn {target!r} was still missing `running` when the first session went idle; "
                "the turns did not overlap")
        peer.call("session/close", {"sessionId": other}, "CloseSessionResponse")
        assert peer.response(peer.request("session/prompt", prompt(other, "Closed")))["error"]["code"] == -32002
        print("PASS v2 two sessions on one connection; concurrent turns; per-session close isolation")
        # session/delete removes the session from the list and its slot.
        doomed = peer.call("session/new", {"cwd": str(root)}, "NewSessionResponse")["sessionId"]
        peer.call("session/delete", {"sessionId": doomed}, "DeleteSessionResponse")
        assert peer.response(peer.request("session/prompt", prompt(doomed, "gone")))["error"]["code"] == -32002
        assert all(x["sessionId"] != doomed for x in
                   peer.call("session/list", {}, "ListSessionsResponse")["sessions"])
        # Deleting it again is a durable no-op: the adapter still forwards the
        # request, the host answers success, and the empty payload carries no
        # state to clean up a second time.
        repeated = peer.response(peer.request("session/delete", {"sessionId": doomed}))
        assert "error" not in repeated, repeated
        assert repeated["result"] == {}, repeated
        print("PASS v2 session/delete drops the session and its connection slot")
        # A 255-character key is the accepted upper bound; the 256-character
        # key above was rejected without creating a receipt.
        key = "k" * 255
        args = prompt(sid, "Please reply to this ACP v2 verification prompt.", key)
        start = len(peer.frames)
        request = peer.request("session/prompt", args)
        duplicate = peer.request("session/prompt", args)
        receipt = peer.response(request, "PromptResponse")
        message_id = receipt["result"]["messageId"]
        assert peer.response(duplicate, "PromptResponse")["result"]["messageId"] == message_id
        peer.update(start, "user_message", messageId=message_id)
        peer.idle(start)
        assert any(x["sessionId"] == sid for x in peer.call("session/list", {}, "ListSessionsResponse")["sessions"])
        emitted = [frame["params"]["update"] for frame in peer.frames[start:] if
                   frame.get("method") == "session/update"]
        assert sum(update.get("messageId") == message_id for update in emitted) == 1
        assert any(update["sessionUpdate"] == "agent_message_chunk" for update in emitted)
        assert peer.response(peer.request("session/prompt", prompt(sid, "Changed", key)))["error"]["code"] == -32602
        assert peer.frames.index(receipt) < next(i for i in range(start, len(peer.frames)) if
               peer.frames[i].get("params", {}).get("update", {}).get("sessionUpdate") == "agent_message_chunk")
        print("PASS v2 negotiate/new/list; committed echo + early ACK; streamed answer, idle, keyed dedup/conflict")

        # S4: replay ordering and the deferred queue. The host pushes the
        # configuration snapshot and command table before its resume reply; those
        # live updates must be parked and flushed after the reply, never lost or
        # interleaved with the replay sequence.
        replay_at = len(peer.frames)
        resume = peer.request("session/resume", {
            "sessionId": sid, "cwd": str(root), "replayFrom": {"type": "start"}
        })
        response = peer.response(resume, "ResumeSessionResponse")
        assert "result" in response, response
        updates = [f["params"]["update"] for f in peer.frames[replay_at:peer.frames.index(response)]
                   if f.get("method") == "session/update"]
        assert sum(u["sessionUpdate"] == "replay_complete" for u in updates) == 1, updates[-5:]
        boundary = next(i for i, u in enumerate(updates) if u["sessionUpdate"] == "replay_complete")
        assert updates[boundary + 1]["state"] == "idle", updates[boundary + 1:]
        assert not any(u["sessionUpdate"] in ("available_commands_update", "config_option_update")
                       for u in updates[boundary + 1:]), updates[boundary + 1:]
        after_at = peer.frames.index(response) + 1
        # Completion fence: the adapter writes the deferred updates immediately
        # after the reply, before it reads the next request. Waiting for a later
        # response therefore closes the flush window; counting before that would
        # miss a duplicate that arrives after the first matching frame.
        fence = peer.response(peer.request("session/list", {"cwd": str(root), "limit": 1}),
                              "ListSessionsResponse")
        fence_at = peer.frames.index(fence)
        flushed = [f["params"]["update"] for f in peer.frames[after_at:fence_at]
                   if f.get("method") == "session/update"
                   and f["params"]["sessionId"] == sid]
        assert sum(u.get("sessionUpdate") == "available_commands_update"
                   for u in flushed) == 1, "deferred commands were lost or duplicated"
        assert sum(u.get("sessionUpdate") == "config_option_update"
                   for u in flushed) == 1, "deferred options were lost or duplicated"
        print("PASS v2 replay order replay_complete -> state -> reply; "
              "deferred live metadata flushed exactly once after the reply")

        # S4 limitation, asserted deterministically: a replay requested while the
        # session's turn is executing is refused by the shared host's per-session
        # prompt lock. The adapter reports one stable Peri code for it, so the
        # probe asserts the *shape of the limited rejection*, not a successful
        # replay. If the host policy changes, update this branch explicitly.
        active_sid = peer.call("session/new", {"cwd": str(root)}, "NewSessionResponse")["sessionId"]
        start = len(peer.frames)
        held = peer.request("session/prompt", prompt(active_sid, "[[tool:hold]] active turn replay probe"))
        peer.response(held, "PromptResponse")
        peer.until(lambda f: f in peer.frames[start:]
                   and f.get("method") == "session/update"
                   and f["params"]["sessionId"] == active_sid
                   and f["params"]["update"].get("sessionUpdate") == "tool_call_update")
        active = peer.response(peer.request("session/resume", {
            "sessionId": active_sid, "cwd": str(root), "replayFrom": {"type": "start"}
        }))
        assert "error" in active, active
        assert active["error"]["code"] == -32020, active
        assert active["error"]["data"]["reason"] == "session_busy", active
        assert active["error"]["data"]["sessionId"] == active_sid, active
        print("PASS v2 active-turn replay refused deterministically: -32020 reason=session_busy "
              "(limited rejection, not a successful replay)")
        peer.send({"method": "session/cancel", "params": {"sessionId": active_sid}})
        peer.until(lambda f: f in peer.frames[start:]
                   and f.get("method") == "session/update"
                   and f["params"]["sessionId"] == active_sid
                   and f["params"]["update"].get("sessionUpdate") == "state_update"
                   and f["params"]["update"].get("state") == "idle"
                   and f["params"]["update"].get("stopReason") == "cancelled")
        peer.call("session/delete", {"sessionId": active_sid}, "DeleteSessionResponse")

        peer.call("session/close", {"sessionId": sid}, "CloseSessionResponse")
        assert peer.response(peer.request("session/prompt", prompt(sid, "Closed")))["error"]["code"] == -32002

        # S4: session/list pages over the durable keyset. Three sessions with
        # history make a page size of one meaningful; `limit` is a Peri
        # extension (the pinned request has no page-size field).
        third = peer.call("session/new", {"cwd": str(root)}, "NewSessionResponse")["sessionId"]
        start = len(peer.frames)
        peer.call("session/prompt", prompt(third, "Third paged session."), "PromptResponse")
        peer.until(lambda f: f in peer.frames[start:]
                   and f.get("method") == "session/update"
                   and f["params"]["sessionId"] == third
                   and f["params"]["update"].get("sessionUpdate") == "state_update"
                   and f["params"]["update"].get("state") == "idle")
        full = peer.call("session/list", {"cwd": str(root)}, "ListSessionsResponse")
        full_ids = [entry["sessionId"] for entry in full["sessions"]]
        assert len(full_ids) >= 3, full_ids
        assert len(set(full_ids)) == len(full_ids), full_ids
        paged = page_through(peer, 1, str(root))
        assert paged == full_ids, (paged, full_ids)
        assert len(paged) == len(set(paged)), paged
        assert {sid, other, third} <= set(paged), (sid, other, third, paged)
        assert peer.response(peer.request("session/list", {"cursor": "not-a-cursor"}))["error"]["code"] == -32602
        assert peer.call("session/list", {"cwd": str(root / "no-such-directory")},
                         "ListSessionsResponse")["sessions"] == []
        first_page = peer.call("session/list", {"cwd": str(root), "limit": 2}, "ListSessionsResponse")
        assert len(first_page["sessions"]) <= 2, first_page
        first_ids = [entry["sessionId"] for entry in first_page["sessions"]]
        restart_cursor = first_page.get("nextCursor")
        assert restart_cursor and len(first_ids) == 2, first_page
        tail_ids = page_through(peer, 2, str(root), cursor=restart_cursor)
        assert first_ids + tail_ids == full_ids, (first_ids, tail_ids, full_ids)
        assert len(tail_ids) == len(set(tail_ids)), tail_ids
        print("PASS v2 session/list limit=1 order/no duplicates/termination; limit=2 capped and "
              "resumed without gaps; exact cwd; invalid cursor -32602")
        peer.close()

        restored = Peer(binary, root, schema)
        peers.append(restored)
        restored.sid = sid
        # The cursor captured in the previous process keeps the same durable
        # keyset position in the new one.
        tail = page_through(restored, 2, str(root), cursor=restart_cursor)
        assert tail == tail_ids, (tail, tail_ids)
        print("PASS v2 session/list cursor remains valid in a new process (durable keyset position)")
        assert restored.response(restored.request("session/resume", {
            "sessionId": sid, "cwd": str(root), "replayFrom": {"type": "unsupported"}
        }))["error"]["code"] == -32602
        replay_at = len(restored.frames)
        resume = restored.request("session/resume", {"sessionId": sid, "cwd": str(root), "replayFrom": {"type": "start"}})
        response = restored.response(resume, "ResumeSessionResponse")
        assert "result" in response, response
        updates = [f["params"]["update"] for f in restored.frames[replay_at:restored.frames.index(response)]
                   if f.get("method") == "session/update"]
        assert sum(u["sessionUpdate"] == "replay_complete" for u in updates) == 1
        boundary = next(i for i, u in enumerate(updates) if u["sessionUpdate"] == "replay_complete")
        assert any(u.get("messageId") == message_id for u in updates[:boundary])
        assert updates[boundary + 1]["state"] == "idle"
        start = len(restored.frames)
        request = restored.request("session/prompt", prompt(sid, "A second turn on the restored session"))
        restored.response(request, "PromptResponse")
        restored.idle(start)
        start = len(restored.frames)
        request = restored.request("session/prompt", prompt(sid, "Cancel this streaming turn after insertion"))
        receipt = restored.response(request, "PromptResponse")
        assert "messageId" in receipt["result"]
        pending = restored.request("session/prompt", prompt(sid, "This queued prompt must not run"))
        restored.send({"method": "$/cancel_request", "params": {"requestId": pending}})
        assert restored.response(pending)["error"]["code"] == -32800
        restored.send({"method": "session/cancel", "params": {"sessionId": sid}})
        restored.idle(start, "cancelled")
        restored.call("session/close", {"sessionId": sid}, "CloseSessionResponse")
        restored.call("session/close", {"sessionId": sid}, "CloseSessionResponse")
        restored.close()
        reopened = Peer(binary, root, schema)
        peers.append(reopened)
        reopened.sid = sid
        reopened.call("session/resume", {"sessionId": sid, "cwd": str(root),
                                        "replayFrom": {"type": "start"}}, "ResumeSessionResponse")
        assert "This queued prompt must not run" not in json.dumps(reopened.frames)
        reopened.call("session/close", {"sessionId": sid}, "CloseSessionResponse")
        reopened.close()
        print("PASS v2 reopen same DB/root; replay and state ordering; fresh turn; both cancellation scopes; durable withdrawal; idempotent close")

        # S2: a key's message identity is durable. Same DB, same cwd, new process:
        # the retry returns the original messageId, inserts nothing, and replay
        # shows the message exactly once; different content under the key is
        # `-32602` rather than a silent dedup. Keys are scoped to the session.
        durable = Peer(binary, root, schema)
        peers.append(durable)
        durable.sid = sid
        durable.call("session/resume", {"sessionId": sid, "cwd": str(root)},
                     "ResumeSessionResponse")
        key = "s2-" + "k" * 200
        text = "Durable idempotent submission."
        start = len(durable.frames)
        receipt = durable.call("session/prompt", prompt(sid, text, key), "PromptResponse")
        durable_message = receipt["messageId"]
        durable.idle(start)
        durable.close()

        retry = Peer(binary, root, schema)
        peers.append(retry)
        retry.sid = sid
        retry.call("session/resume", {"sessionId": sid, "cwd": str(root)},
                   "ResumeSessionResponse")
        before = len(retry.frames)
        again = retry.call("session/prompt", prompt(sid, text, key), "PromptResponse")
        assert again["messageId"] == durable_message, again
        conflict = retry.response(retry.request("session/prompt", prompt(sid, text + " edited", key)))
        assert conflict["error"]["code"] == -32602, conflict
        fresh = retry.call("session/new", {"cwd": str(root)}, "NewSessionResponse")["sessionId"]
        other = retry.call("session/prompt", prompt(fresh, text, key), "PromptResponse")
        assert other["messageId"] != durable_message, "keys are scoped to one session"
        retry.until(lambda f: f.get("method") == "session/update"
                    and f["params"]["sessionId"] == fresh
                    and f["params"]["update"].get("sessionUpdate") == "state_update"
                    and f["params"]["update"].get("state") == "idle")
        # The replay-echo window stays open until every following reply and the
        # new session's `idle` are consumed: a retry ACK can arrive before a host
        # `user_message` echo of the same delivery, and stopping at the ACK would
        # leave that echo unobserved.
        assert not any(f.get("method") == "session/update"
                       and f["params"]["update"].get("messageId") == durable_message
                       for f in retry.frames[before:]), "a retry must not replay the user message"
        retry.close()

        counted = Peer(binary, root, schema)
        peers.append(counted)
        counted.sid = sid
        replay_at = len(counted.frames)
        resume = counted.request("session/resume", {"sessionId": sid, "cwd": str(root),
                                                   "replayFrom": {"type": "start"}})
        response = counted.response(resume, "ResumeSessionResponse")
        assert "result" in response, response
        replayed = [f["params"]["update"] for f in counted.frames[replay_at:counted.frames.index(response)]
                    if f.get("method") == "session/update"]
        # A replayed message is one `user_message` boundary plus its chunk; the
        # boundary count is the number of inserted messages.
        seen = sum(u.get("sessionUpdate") == "user_message"
                   and u.get("messageId") == durable_message for u in replayed)
        assert seen == 1, "the retried submission must be replayed exactly once, got " \
            f"{seen}: " + json.dumps([(u.get("sessionUpdate"), u.get("messageId"))
                                      for u in replayed])[:2000]
        counted.call("session/close", {"sessionId": sid}, "CloseSessionResponse")
        counted.close()
        print("PASS v2 idempotency key survives a restart; same key retried once, "
              "different content -32602, keys scoped to the session")

        # Explicit bypass must be overridden by the negotiated v2 connection;
        # otherwise this probe would see the tool auto-approved and fail.
        approval = Peer(binary, root, schema, permission="bypass")
        peers.append(approval)
        approval.sid = approval.call("session/new", {"cwd": str(root)}, "NewSessionResponse")["sessionId"]
        start = len(approval.frames)
        request = approval.request("session/prompt", prompt(approval.sid, "[[tool:verify]] approval probe"))
        approval.response(request, "PromptResponse")
        permission = approval.until(lambda f: f.get("method") == "session/request_permission")
        approval.check("RequestPermissionRequest", permission["params"])
        approval.update(start, "state_update", state="requires_action")
        options = permission["params"]["options"]
        reject = next(o["optionId"] for o in options if o["kind"] == "reject_once")
        approval.send({"id": permission["id"], "result": {"outcome": {"outcome": "selected", "optionId": reject}}})
        approval.idle(start)
        assert not (root / "approval-probe.txt").exists()
        start = len(approval.frames)
        request = approval.request("session/prompt", prompt(approval.sid, "[[tool:verify]] cancel approval"))
        approval.response(request, "PromptResponse")
        permission = approval.until(lambda f: f in approval.frames[start:]
                                    and f.get("method") == "session/request_permission")
        approval.send({"method": "session/cancel", "params": {"sessionId": approval.sid}})
        cancelled = approval.until(lambda f: f.get("method") == "$/cancel_request"
                                   and f.get("params", {}).get("requestId") == permission["id"])
        assert cancelled["params"]["requestId"] == permission["id"]
        approval.idle(start, "cancelled")
        assert not (root / "approval-probe.txt").exists()
        approval.call("session/close", {"sessionId": approval.sid}, "CloseSessionResponse")
        approval.close()
        print("PASS v2 real permission request, requires_action, rejection, peer cancellation, idle, no tool side effect")

        # S3: the configuration surface is the same on every entry point, and the
        # mode it exposes is the connection's actual approval policy.
        config = Peer(binary, root, schema)
        peers.append(config)
        new = config.call("session/new", {"cwd": str(root)}, "NewSessionResponse")
        config.sid = sid = new["sessionId"]
        options = new.get("configOptions") or []
        assert options, f"session/new must advertise config options: {new}"
        assert all("id" not in option for option in options), options
        ids = [option["configId"] for option in options]
        assert ids[:3] == ["mode", "model", "thinking_effort"], ids
        mode = options[0]
        assert mode["type"] == "select" and mode["category"] == "mode", mode
        assert mode["currentValue"] == "default", mode
        assert "bypass" in [value["value"] for value in mode["options"]], mode
        commands = config.update(0, "available_commands_update")
        listed = commands["params"]["update"]["availableCommands"]
        assert listed and all(command["type"] == "command" for command in listed), listed
        assert "compact" in [command["name"] for command in listed], listed
        print("PASS v2 session/new ConfigOptions + AvailableCommands v2 shapes")

        start = len(config.frames)
        changed = config.call("session/set_config_option", {
            "sessionId": sid, "configId": "mode", "type": "id", "value": "bypass"
        }, "SetSessionConfigOptionResponse")
        assert all("id" not in option for option in changed["configOptions"]), changed
        selected = next(o for o in changed["configOptions"] if o["configId"] == "mode")
        assert selected["currentValue"] == "bypass", selected
        update = config.update(start, "config_option_update")
        assert next(o for o in update["params"]["update"]["configOptions"]
                    if o["configId"] == "mode")["currentValue"] == "bypass", update
        # An unknown value, option or session is refused and leaves the
        # configuration untouched; a boolean value type is not advertised.
        for params in [
            {"sessionId": sid, "configId": "mode", "type": "id", "value": "nonsense"},
            {"sessionId": sid, "configId": "nope", "type": "id", "value": "bypass"},
            {"sessionId": sid, "configId": "mode", "type": "boolean", "value": True},
        ]:
            refusal = config.response(config.request("session/set_config_option", params))["error"]
            assert refusal["code"] == -32602, refusal
        missing = "00000000-0000-7000-8000-000000000002"
        unknown = config.response(config.request("session/set_config_option", {
            "sessionId": missing, "configId": "mode", "type": "id", "value": "bypass"
        }))["error"]
        assert unknown["code"] == -32002 and unknown["data"]["sessionId"] == missing, unknown
        print("PASS v2 set_config_option projects configOptions and refuses unknown input")

        # The changed mode governs the next turn: the tool the default policy
        # asked about above now runs without a permission request, so the refused
        # requests above cannot have reset the mode either.
        start = len(config.frames)
        config.response(config.request("session/prompt", prompt(sid, "[[tool:verify]] bypass mode probe")),
                        "PromptResponse")
        config.until(lambda f: f in config.frames[start:]
                     and f.get("method") == "session/update"
                     and f["params"]["sessionId"] == sid
                     and f["params"]["update"].get("sessionUpdate") == "state_update"
                     and f["params"]["update"].get("state") == "idle")
        assert not any(f.get("method") == "session/request_permission" for f in config.frames[start:]), \
            "the new mode must apply to the next turn's approval policy"
        assert (root / "approval-probe.txt").exists(), "the bypassed tool must have run"
        usage = config.update(start, "usage_update")["params"]["update"]
        # The stream reports 37 prompt tokens and 5 output tokens. Context
        # occupancy counts only the prompt seen by this model invocation.
        assert usage["used"] == 37 and isinstance(usage["size"], int), usage
        assert set(usage) == {"sessionUpdate", "used", "size"}, usage
        config.call("session/close", {"sessionId": sid}, "CloseSessionResponse")
        config.close()
        print("PASS v2 mode change governs the next turn; UsageUpdate carries used/size only")

    finally:
        for peer in peers:
            if peer.agent.poll() is None:
                peer.agent.kill()
                peer.agent.wait()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("schema", type=Path, nargs="?",
                        default=Path(__file__).resolve().parent / "fixtures" / "acp-v2-schema.json",
                        help="Pinned ACP v2 schema (defaults to the repository fixture)")
    parser.add_argument("--official-client", type=Path,
                        help="Built, unmodified upstream v2_one_shot_client")
    args = parser.parse_args()
    schema = json.loads(args.schema.read_text())
    with tempfile.TemporaryDirectory(prefix="peri-acp-v2-") as temp, contextlib.ExitStack() as stack:
        root = Path(temp).resolve()
        (root / "home").mkdir()
        with socket.socket() as socket_probe:
            socket_probe.bind(("127.0.0.1", 0))
            port = socket_probe.getsockname()[1]
        stub = subprocess.Popen(
            ["node", str(Path(__file__).resolve().parents[2] / "peri-swarm/scripts/local_model_stub.mjs")],
            env={**os.environ, "PERI_STUB_PORT": str(port), "PERI_STUB_CHUNK_DELAY_MS": "135",
                 "PERI_STUB_STREAM_USAGE": "1",
                 "PERI_STUB_COMMANDS": json.dumps({
                     "verify": "printf probe > approval-probe.txt",
                     "hold": "sleep 4",
                 })},
            stdout=subprocess.DEVNULL,
        )
        stack.callback(stub.wait)
        stack.callback(stub.terminate)
        for _ in range(100):
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/healthz", timeout=1) as response:
                    assert response.status == 200
                break
            except OSError:
                time.sleep(0.05)
        else:
            raise RuntimeError("Loopback model failed to start")
        (root / "settings.json").write_text(json.dumps({"config": {
            "active_alias": "sonnet",
            "providers": [{"id": "stub", "type": "openai", "apiKey": "not-a-secret",
                           "baseUrl": f"http://127.0.0.1:{port}/v1"}],
            "profiles": {"sonnet": {"provider": "stub", "model": "stub-model"}}
        }}))
        lifecycle(args.binary.resolve(), root, schema)
        if args.official_client:
            launcher = root / "launch-peri"
            command = [str(args.binary.resolve()), "--config-file", str(root / "settings.json"),
                       "--db-path", str(root / "sdk-sessions.sqlite"), "acp", "--cwd", str(root)]
            launcher.write_text("#!/bin/sh\nexec " + shlex.join(command) + "\n")
            launcher.chmod(0o700)
            probe = subprocess.run(
                [str(args.official_client.resolve()), "--command", str(launcher), "Verify ACP v2"],
                capture_output=True, text=True, cwd=root, timeout=30,
                env={**os.environ, "HOME": str(root / "home")},
            )
            assert probe.returncode == 0, probe.stderr
            assert "stub-echo:" in probe.stdout and "Some(EndTurn)" in probe.stderr
            print("PASS upstream Rust ACP 3.5.0 v2_one_shot_client: accepted, streamed, idle, closed")


if __name__ == "__main__":
    main()
