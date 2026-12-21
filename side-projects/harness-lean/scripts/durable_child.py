"""H07.5.6. Real fork, PTY hangup and cold resume with a loopback model.

Run with Python 3.10+ on Linux: python3 scripts/durable_child.py /absolute/path/to/peri
Uses durable_pty.py for the PTY and model server. Each case has its own HOME
and DB. Only the synthetic cases edit a thread, after the first process exits.
"""
import argparse
from contextlib import closing
from hashlib import sha256
import json
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory

from durable_pty import MARKER, RECOVERY, Terminal, model, require, stream


def snapshot(root):
    with closing(sqlite3.connect((root / "threads.db").as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("BEGIN")
        threads = {key: (parent, target, status, work) for key, parent, target, status, work in
                   db.execute("SELECT id,parent_thread_id,json_extract(config,'$.completion_target'),"
                              "agent_status,work_state FROM threads")}
        pending = db.execute("SELECT thread_id,id,source FROM thread_mq").fetchall()
        entries, results, failures = {}, [], []
        for owner, key, content in db.execute(
                "SELECT thread_id,message_id,content FROM messages "
                "WHERE role='system_reminder' AND excluded=0 ORDER BY rowid"):
            row = json.loads(content)["reminder"]
            if row["source"] == "session_recovery" and row["kind"] == "entry":
                require(owner not in entries, f"Extra recovery row for {owner}")
                entries[owner] = sorted(row["metadata"]["candidate_thread_ids"])
            if row["source"] == "session_recovery" and row["kind"] == "entry_failures":
                failures.append((owner, row["body"]))
            if row["source"] == "subagent":
                data = row["metadata"]
                require(data["recovered"] and data["state"] == "completed" and
                        data["parent_thread_id"] == owner, f"Bad result {data}")
                results.append((data["child_thread_id"], owner, key))
        return threads, pending, entries, results, failures


def call(tui, server):
    tui.wait(lambda: not server.inbox.empty(), "model request")
    owner, body, answer = server.inbox.get_nowait()
    return owner, json.dumps(body["messages"], ensure_ascii=False), answer


def crash(binary, root, server, count):
    with Terminal(binary, root) as tui:
        tui.pause(2)
        tui.send(MARKER + "\r")
        sid, text, parent = call(tui, server)
        require(MARKER in text, "Wrong root prompt")
        children = {}
        for i in range(count):
            prompt = f"H075-child-task-{i}"
            parent.put(stream("", (f"spawn-{i}", "Agent", {"fork": True, "prompt": prompt})))
            pair = {owner: (text, reply) for owner, text, reply in
                    (call(tui, server), call(tui, server))}
            _, parent = pair.pop(sid)
            child, (text, reply) = pair.popitem()
            require(child not in children and prompt in text, "Expected a new forked thread")
            children[child] = reply
        before = snapshot(root)
        require(before == ({sid: (None, None, "active", "working"), **{
            c: (sid, sid, "active", "working") for c in children}}, [], {}, [], []),
            f"Unexpected state before crash: {before}")
        tui.hangup()
        for reply in [parent, *children.values()]:
            reply.put(None)
        require(snapshot(root) == before, "State changed during hangup")
        return sid, list(children)


def run(binary, root, server, case):
    layered = case in ("redirect", "nested")
    sid, children = crash(binary, root, server, 2 if layered else 1)
    child, recipient = children[-1], children[0] if layered else sid
    historical = recipient if case == "nested" else sid
    invalid = case in ("missing", "outside")
    target = {"missing": None, "outside": "absent-target"}.get(case, recipient)
    if case != "natural":
        # No other edits. Keep the real forked histories, including in the
        # artificial nested case, where only the parent column and route change.
        with closing(sqlite3.connect(root / "threads.db")) as db:
            change = db.execute("UPDATE threads SET parent_thread_id=?,"
                                "config=json_set(config,'$.completion_target',?) WHERE id=?",
                                (historical, target, child))
            require(change.rowcount == 1, "Fixture edit failed")
            db.commit()
    require(snapshot(root)[0][child] == (historical, target, "active", "working"),
            "Wrong child state at resume")
    print(f"{case}: root={sid}, child={child}, historical={historical}, target={target}", flush=True)
    with Terminal(binary, root, sid) as tui:
        expected = {sid: [] if invalid else [children[0]]}
        if layered:
            expected[recipient] = [child]
        if not invalid:
            expected[child] = []
        # A nested worker must finish before its historic lead can run.
        first = set(expected) - ({recipient} if case == "nested" else set())
        held = {}
        for _ in first:
            owner, text, reply = call(tui, server)
            require(owner in first and owner not in held and RECOVERY in text,
                    f"Unexpected first request: {owner}")
            if invalid:
                # The failure must already be committed to count its absence
                # in this input as evidence of different visibility.
                diagnostics = snapshot(root)[4]
                require(len(diagnostics) == 1 and diagnostics[0][0] == owner and
                        child in diagnostics[0][1] and "completion target" in diagnostics[0][1],
                        "No committed failure at the model checkpoint")
                require("completion target" not in text and
                        "进入会话时有部分恢复准备失败" not in text, "Diagnostic leaked into input")
            held[owner] = reply
        tui.pause(0.3)
        require(server.inbox.empty(), "Unexpected concurrent call")
        path = [] if invalid else [(child, target)]
        if layered:
            path.append((recipient, sid))
        ids = {}
        for sender, receiver in path:
            held.pop(sender).put(stream(f"finished-{sender}"))
            tui.wait(lambda: snapshot(root)[0][sender][2:] == ("done", "idle"), "child settlement")
            if receiver in held:
                # A held request keeps the recipient from consuming the new
                # message yet. Check that exact MQ id again after handoff.
                pending = [row for row in snapshot(root)[1] if row[2] == "sub_agent_complete"]
                require(len(pending) == 1 and pending[0][0] == receiver, f"Wrong queue: {pending}")
                ids[sender, receiver] = pending[0][1]
                held.pop(receiver).put(stream("continue"))
            owner, text, reply = call(tui, server)
            marker = r"state: completed\nstop_reason: end_turn\nchild_thread_id: "
            require(owner == receiver and text.count(marker) == 1 and marker + sender in text,
                    "Result not in the intended recipient's input")
            held[owner] = reply
        held.pop(sid).put(stream("root-final"))
        tui.wait(lambda: snapshot(root)[0][sid][3] == "idle", "root idle")
        tui.pause(1)
        threads, pending, entries, results, failures = snapshot(root)
        require(not held and server.inbox.empty(), "Extra model work")
        require(entries == expected and not pending, f"Recovery rows {entries}, MQ {pending}")
        require([(c, t) for c, t, _ in results] == path, f"Wrong history: {results}")
        keys = {key for _, _, key in results}
        require(len(keys) == len(path) and all((c, t, k) in results for (c, t), k in ids.items()),
                "Result identity changed on handoff")
        require(len(failures) == int(invalid) and all(
            owner == sid and child in body and "completion target" in body
            for owner, body in failures), f"Unexpected failure notice: {failures}")
        status, work = ("active", "working") if invalid else ("done", "idle")
        require(threads[child] == (historical, target, status, work),
                f"Wrong child end state: {threads}")
        tui.stop()
        print(f"PASS {case}: entries={len(entries)}, observed MQ ids={len(ids)}, "
              f"history results={len(results)}, failures={len(failures)}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("peri", type=Path)
    binary = parser.parse_args().peri.resolve(strict=True)
    print("peri SHA256", sha256(binary.read_bytes()).hexdigest(), flush=True)
    for case in ("natural", "redirect", "nested", "missing", "outside"):
        with TemporaryDirectory(prefix="h075-child-") as directory:
            root = Path(directory).resolve()
            with model(root) as server:
                run(binary, root, server, case)


if __name__ == "__main__":
    main()
