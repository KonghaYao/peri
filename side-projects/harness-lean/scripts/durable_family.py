"""H07.5.6. Compare one normal fork with four Linux SIGKILL histories.

Run python3 -B scripts/durable_family.py /absolute/path/to/peri (Peri 5.9.1).
All database observations use SQLite mode=ro. Only the test's own TUI dies.
The controlled model answers from the actual parent request. A difference
in the final answer is a counterexample, not a failure of the test harness.
"""
import argparse
from collections import Counter
from contextlib import ExitStack, closing
from hashlib import sha256
import json
from pathlib import Path
import re
import signal
import sqlite3
from tempfile import TemporaryDirectory

from durable_child import call
from durable_pty import MARKER, RECOVERY, Terminal, exchanges, model, require, stream

TASK = "H075-family-read-code"
TOKEN = "child-code-73491"
SPAWN = "spawn-family"


def snapshot(root):
    with closing(sqlite3.connect((root / "threads.db").as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("BEGIN")
        threads = {tid: (parent, target, status, work) for tid, parent, target, status, work in
                   db.execute("SELECT id,parent_thread_id,json_extract(config,'$.completion_target'),"
                              "agent_status,work_state FROM threads")}
        mq = db.execute("SELECT thread_id,id,source,payload_json FROM thread_mq").fetchall()
        rows = db.execute("SELECT thread_id,message_id,role,content FROM messages "
                          "WHERE excluded=0 ORDER BY rowid").fetchall()
        return threads, mq, rows


def parent_answer(text):
    # The same parser runs for every parent request carrying a completion.
    codes = re.findall(r"child-code-([0-9]+)", text)
    require(len(codes) <= 1, "Duplicate result text in one model input")
    return "parent-read-" + codes[0] if codes else "parent-result-unavailable"


def run(binary, root, server, cuts):
    calls, visible = Counter(), []
    pids = []

    def start(sid=None):
        t = stack.enter_context(Terminal(binary, root, sid))
        pids.append(t.proc.pid)
        return t

    def read(t):
        owner, text, reply = call(t, server)
        calls[owner] += 1
        return owner, text, reply

    def pair(t):
        by_id = {o: (text, answer) for o, text, answer in (read(t), read(t))}
        require(len(by_id) == 2 and sid in by_id, "Expected one request each from parent and child")
        parent_text, parent = by_id.pop(sid)
        child_id, (child_text, worker) = by_id.popitem()
        require(TASK in child_text and MARKER in parent_text and TOKEN not in parent_text,
                "Unexpected input before child completion")
        if len(pids) > 1:
            require(RECOVERY in parent_text and RECOVERY in child_text, "Unmarked restart")
        return child_id, parent, worker

    def restart(t, at, *held):
        before = snapshot(root)
        t.proc.kill()
        require(t.proc.wait(timeout=8) == -signal.SIGKILL, "Expected SIGKILL")
        for reply in held:
            reply.put(None)
        stack.close()
        require(server.inbox.empty() and snapshot(root) == before, f"Unstable crash point {at}")
        print(f"  SIGKILL pid={t.proc.pid} at={at} pending={len(before[1])} rows={len(before[2])}")
        return start(sid)

    def receive(t):
        owner, text, reply = read(t)
        require(owner == sid and text.count("后台任务结果") == 1 and
                f"child_thread_id: {child}" in text and MARKER in text, "Missing parent notice")
        threads, mq, rows = snapshot(root)
        require(threads == done and not mq, "Settlement lost")
        notices = [(o, k, json.loads(c)["reminder"]) for o, k, r, c in rows
                   if r == "system_reminder" and json.loads(c)["reminder"]["source"] == "subagent"]
        require(len(notices) == 1, f"Expected one result, found {len(notices)}")
        receiver, key, notice = notices[0]
        data = notice["metadata"]
        require((receiver, key, notice["kind"], data["child_thread_id"]) ==
                (sid, delivery, "completed", child), "Wrong result identity or recipient")
        require(notice["body"] == body, "Body changed between MQ and history")
        require(json.dumps(body, ensure_ascii=False)[1:-1] in text, "Notice not in model request")
        require((TOKEN in body) == (TOKEN in text), "Output visibility differed in model request")
        visible.append(TOKEN in text)
        return reply, parent_answer(text)

    with ExitStack() as stack:
        tui = start()
        tui.pause(2)
        tui.send(MARKER + "\r")
        sid, text, reply = read(tui)
        require(MARKER in text and TOKEN not in text, "Wrong initial input")
        reply.put(stream("", (SPAWN, "Agent", {"fork": True, "prompt": TASK})))
        child, parent, worker = pair(tui)
        active = {sid: (None, None, "active", "working"), child: (sid, sid, "active", "working")}
        done = {**active, child: (sid, sid, "done", "idle")}
        require(snapshot(root)[:2] == (active, []), "Expected two active threads")
        print(f"  parent={sid} child={child}")
        if "running" in cuts:
            tui = restart(tui, "running", parent, worker)
            resumed, parent, worker = pair(tui)
            require(resumed == child and snapshot(root)[:2] == (active, []), "Changed fork")
        worker.put(stream(TOKEN))
        tui.wait(lambda: snapshot(root)[0] == done, "child settlement")
        pending = snapshot(root)[1]
        require(len(pending) == 1, "Expected exactly one queued completion")
        destination, delivery, source, payload = pending[0]
        require((destination, source) == (sid, "sub_agent_complete"), "Wrong queue")
        body = json.loads(payload)["reminder"]["body"]
        require(f"child_thread_id: {child}" in body, "Wrong child named at enqueue")
        print(f"  result={delivery} destination={destination} payload_has_code={TOKEN in body}")
        print(f"  body={json.dumps(body, ensure_ascii=False)}")
        if "queued" in cuts:
            tui = restart(tui, "queued", parent)
        else:
            parent.put(stream("continue"))
        response, final = receive(tui)
        if "received" in cuts:
            tui = restart(tui, "received", response)
            response, final = receive(tui)
        response.put(stream(final))
        tui.wait(lambda: snapshot(root)[0][sid][3] == "idle", "root idle")
        tui.pause(1)
        require(server.inbox.empty(), "Extra request")
        tui.stop()
        threads, mq, rows = snapshot(root)
        require(threads == {**done, sid: (None, None, "active", "idle")} and not mq,
                "Wrong final state")
        require(exchanges(root, sid, SPAWN) == ["assistant", "tool"], "Repeated or lost fork")
        require(sum(o == sid and r == "user" and MARKER in c for o, _, r, c in rows) == 1,
                "Repeated or lost prompt")
        child_replies = [c for o, _, r, c in rows if o == child and r == "assistant"]
        require(len(child_replies) == 1 and TOKEN in child_replies[0], "Wrong saved child output")
        texts = [block["text"] for o, _, r, c in rows if o == sid and r == "assistant"
                 for block in json.loads(c)["message"]["content"] if block["type"] == "text"]
        require(texts == ([] if "queued" in cuts else ["continue"]) + [final],
                f"Wrong saved parent messages: {texts}")
        notices = [(o, k) for o, k, r, c in rows if r == "system_reminder" and
                   json.loads(c)["reminder"]["source"] == "subagent"]
        require(notices == [(sid, delivery)], "Wrong final completion count")
        print(f"  pids={pids} parent_calls={calls[sid]} child_calls={calls[child]} "
              f"saved_child={TOKEN} result_history=1 result_requests={len(visible)} "
              f"code_in_requests={visible} final={final} final_commits=1 "
              "child=done/idle parent=active/idle mq=0")
        return TOKEN in body, visible[-1], final


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("peri", type=Path)
    binary = parser.parse_args().peri.resolve(strict=True)
    print("peri SHA256", sha256(binary.read_bytes()).hexdigest())
    for cuts in [(), ("running",), ("queued",), ("received",), ("running", "queued", "received")]:
        print("case", "+".join(cuts) or "control")
        with TemporaryDirectory(prefix="h075-family-") as directory:
            root = Path(directory).resolve()
            with model(root) as server:
                observed = run(binary, root, server, cuts)
        if not cuts:
            require(observed == (True, True, "parent-read-73491"), "Control failed")
            control = observed
        label = "MATCH" if observed == control else "COUNTEREXAMPLE"
        print(f"  {label} child output visibility and final answer vs control")


if __name__ == "__main__":
    main()
