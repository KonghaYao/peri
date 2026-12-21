"""Run after lake build AgentKernel.Queue. Requires Python 3.10+, SQLite 3.37+ and rustc.

Compare the Rust selection loop, SQLite statements and Lean models on fixed
schedules. The bounded gate below is an experiment, not a Peri API.
"""

import json
from pathlib import Path
import subprocess
import tempfile

import intake
from mq_recovery import (
    A, B, BEGIN, EARLY, ENQUEUE, FACT, LATE, POLICY, PROMOTE, QUEUE, REMOVE, ROW,
    THREAD, check, connect, enqueue, expect, handoff, initialize, payload, run, unique,
)

ROOT = Path(__file__).resolve().parents[1]
SOURCE = (intake.SESSION / "message_queue/message_queue.rs").read_text(encoding="utf-8")
LIMIT = int(unique(r"const RECEIVE_BATCH_LIMIT: usize = (\d+);", SOURCE))


def compile_selector(binary):
    # Reuse intake's policy methods, wake predicate and domain stand-ins. Only
    # nonempty UserInput prompts occur here. The selection excludes one optional ID.
    types = intake.source().split("fn run(", 1)[0].replace("HookStopIntent, Other",
                                                           "HookStopIntent, UserInput")
    eligible = intake.extract(SOURCE, "fn is_eligible_for_receive(entry:", "/// 控制面 header",
                              "59bdbfa31755d47e207f3f793d55004055b7e2e9b24e068285fb3c110d02e0cf")
    source = intake.extract(SOURCE, "fn source_is_eligible(source:", "/// 空内容 Prompt",
                            "93b36373c2981d1a27f9578078f79e38da5524e68d80207f008a4630fd8a2c9c")
    loop = intake.extract(SOURCE, "        let mut items = Vec::new();", "        Ok(items)",
                          "793422255431fc8572f872acde4f08297f94c6ce5f100ab51aef4c798962a057")
    program = types + eligible + source + f"const RECEIVE_BATCH_LIMIT: usize = {LIMIT};" + """
type MessageId = usize;
fn main() {
    let mut ids = std::env::args().skip(1).map(|arg| arg.parse::<usize>().unwrap());
    let exclude = ids.next().unwrap();
    let ids: Vec<_> = ids.collect();
    let selection: Vec<_> = ids.iter().copied().filter(|&id| id != exclude).collect();
    let permit = Permit { execution: 1 };
    let entries = ids.into_iter().map(|id| MqEntry {
        id, source: MessageSource::UserInput, kind: MessageKind::Prompt,
        policy: MessagePolicy::ensure_processing(),
        payload: PersistedPayload::Message(BaseMessage::Human { content: "x" }),
    });
""" + loop + """
    println!("{:?}", items.iter().map(|item| {
        assert!(matches!(item.disposition, MqReceiveDisposition::Commit));
        item.entry.id
    }).collect::<Vec<_>>());
}
"""
    subprocess.run(["rustc", "--edition=2021", "-Dwarnings", "-Adead_code", "-C",
                    "strip=symbols", "-o", binary, "-"], input=program, text=True, timeout=120, check=True)


def key(d):
    return f"00000000-0000-4000-8000-{d:012d}"


def pending(db):
    return [int(r[0][-12:]) for r in run(db, QUEUE, THREAD)]


def pages(path, selector, probes):
    initialize(path)
    ids = list(range(1, 2 * LIMIT + 2))
    with connect(path) as db:
        for d in reversed(ids[2:]):
            enqueue(db, key(d), EARLY, 1)
        enqueue(db, A, LATE, 0)
        check(path, [(key(d), EARLY) for d in ids], [], [])

        def select(q, exclude=0):
            return json.loads(subprocess.check_output([selector, str(exclude), *map(str, q)]))

        expect(select(pending(db), 1), ids[1:LIMIT + 1], "ineligible head skipped")
        delivered = []
        for size in [LIMIT, LIMIT, 1]:
            q = pending(db)
            page = select(q)
            expect(len(page), size, "page length")
            handoff(db, [(key(d), EARLY) for d in page])
            delivered.extend(key(d) for d in page)
            enqueue(db, A, LATE, 0)
            tail = pending(db)
            check(path, [(key(d), EARLY) for d in ids[len(delivered):]], delivered, delivered)
            probes.append((f"[Queue.serve {q} [] {LIMIT}, Queue.wait {q} [] {LIMIT}, "
                           f"[Queue.next {len(q)} 0 {LIMIT}]]", [page, tail, [len(tail)]]))
        expect(delivered, list(map(key, ids)), "complete ordered history")
    print("Rust selection + SQLite: 129 pending -> 65 -> 1 -> 0, retries inserted 0, "
          "unselected #1 skipped")


def bounded(db, d, probes):
    # Candidate only. All IDs in this fixture belong to the same thread.
    db.execute(BEGIN)
    q = pending(db)
    seen = [d] if run(db, FACT, key(d)).fetchone() else []
    if d in q or seen:
        decision = "duplicate"
    elif len(q) >= 3:
        decision = "busy"
    else:
        decision = "accept"
        result = run(db, ENQUEUE, THREAD, key(d), EARLY, "prompt", "user_input",
                     POLICY, payload(key(d)), None)
        expect(result.rowcount, 1, "bounded insertion")
        run(db, PROMOTE, THREAD)
    db.execute("COMMIT")
    probes.append((f"admit (Queue.offer 3 {q} {seen} {d})", decision))
    return decision


def pressure(tmp, probes):
    path = tmp / "stale.db"
    initialize(path)
    with connect(path) as left, connect(path) as right:
        # Schedule both capacity checks before either writer starts its transaction.
        for db, d in [(left, 3), (right, 4)]:
            q = pending(db)
            expect(len(q) < 3, True, "preflight")
            probes.append((f"admit (Queue.offer 3 {q} [] {d})", "accept"))
        enqueue(left, key(3), EARLY, 1)
        enqueue(right, key(4), EARLY, 1)
        expect(pending(left), [1, 2, 3, 4], "stale capacity checks over-admit")

    path = tmp / "bounded.db"
    initialize(path)
    with connect(path) as left, connect(path) as right:
        decisions = [bounded(left, 3, probes), bounded(right, 4, probes), bounded(left, 1, probes)]
        check(path, [(key(d), EARLY) for d in (1, 2, 3)], [], [])
        handoff(left, [(A, EARLY)])
        decisions.extend([bounded(right, 4, probes), bounded(left, 1, probes)])
        expect(decisions, ["accept", "busy", "duplicate", "accept", "duplicate"], "gate")
        check(path, [(key(d), EARLY) for d in (2, 3, 4)], [A], [A])
    print("Candidate cap 3: stale preflight -> 4, serialized -> 3,", *decisions)


def reissue(path, stamp, probes):
    initialize(path)
    with connect(path) as db:
        # Save a selection, cancel its row, then reinsert and try the old watermark.
        selected = run(db, QUEUE, THREAD).fetchone()[:2]
        expect(selected, (A, EARLY), "saved selection")
        expect(run(db, REMOVE, THREAD, *selected).rowcount, 1, "cancel user row")
        before = pending(db)
        expect(before, [2], "surviving ID")
        enqueue(db, A, stamp, 1)
        expect(pending(db), [1, 2] if stamp == EARLY else [2, 1], "SQL tie-break")
        probes.append((f"decide (Queue.wait {before} [1] 0 = {pending(db)})", stamp != EARLY))
        matches = run(db, ROW, A).fetchone()[:3] == (THREAD, *selected)
        if matches:
            handoff(db, [selected])
            check(path, [(B, EARLY)], [A], [A])
        else:
            expect(run(db, REMOVE, THREAD, *selected).rowcount, 0, "stale predicate")
            check(path, [(B, EARLY), (A, LATE)], [], [])
        expect(matches, stamp == EARLY, "stale selection")
        probes.append((f"reissued {1 if stamp == EARLY else 2}", int(matches)))


LEAN = """
import AgentKernel.Queue
open AgentKernel
def admit : Queue.Admission → String
  | .accept => "accept"
  | .busy => "busy"
  | .duplicate => "duplicate"
def reissued (stamp : Nat) : Nat :=
  let body : MQ.Body := ⟨1, 1, 1, .userPrompt⟩
  let initial := (MQ.step MQ.empty (.enqueue body 1)).1
  let afterCancel := (MQ.step initial (.cancel 1)).1
  let current := (MQ.step afterCancel (.enqueue body stamp)).1
  match (MQ.step current (.receive 1 1 false)).2 with
  | .committed _ => 1
  | _ => 0
"""


def main():
    expect(LIMIT, 64, "review changed page size")
    probes = []
    with tempfile.TemporaryDirectory() as directory:
        tmp = Path(directory)
        compile_selector(tmp / "selector")
        pages(tmp / "pages.db", tmp / "selector", probes)
        pressure(tmp, probes)
        reissue(tmp / "fresh.db", LATE, probes)
        reissue(tmp / "reuse.db", EARLY, probes)
    program = LEAN + "".join(f"#eval IO.println ({expr})\n" for expr, _ in probes)
    output = subprocess.check_output(["lake", "env", "lean", "-DwarningAsError=true", "--stdin"],
                                     input=program, text=True, timeout=120, cwd=ROOT)
    for line, (expr, expected) in zip(output.splitlines(), probes, strict=True):
        expect(line if isinstance(expected, str) else json.loads(line), expected, expr)
    print(f"Lean: {len(probes)} expected outcomes, including reissue after cancellation "
          "(fresh stamp blocked, reused stamp overtook and committed)")


if __name__ == "__main__":
    main()
