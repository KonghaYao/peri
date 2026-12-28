"""After lake build H32, run python3 -B scripts/file_change.py.

Enumerate publication orders, not OS scheduling. Only the Lean probe uses a
temporary file. Bash receives and produces streams, without a filesystem edit.
"""

import json
import subprocess
from collections import Counter
from itertools import combinations, product
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[1]
INITIAL = [(0, [1, 2, 3]), (1, [4]), (2, None), (0, None)]
# Remove, add, copy from 0, partial batch, strict batch, initial revision guard.
JOBS = [s.split() for s in (
    "r0", "r1", "r2", "a0", "a2", "a3", "c2", "c3", "r0 c2", "c2 r0",
    "b0", "b0 c2", "b0 a1", "s0", "a2 a2", "g0 a3", "g2 r1",
)]

PROBE = """
import H32.FileChange.Scenarios
import Lean.Data.Json
open H32.FileChange

def initial : Project
  | 0 => ⟨0, some [1,2,3]⟩
  | 1 => ⟨1, some [4]⟩
  | 2 => ⟨2, none⟩
  | _ => ⟨0, none⟩

def jobs : Array Job :=
  let base : H32.BatchCommit.Snapshot := ⟨0,[1,2,3]⟩
  let req := [([1],[6,7]),([9],[0]),([3],[])]
  let b : Change := ⟨0,.modify (.edit (.batch base req))⟩
  let s : Change := ⟨0,.modify (.edit (.strict base req))⟩
  let r := fun i => Change.mk i .remove
  let a := fun i => Change.mk i (.create [1,2,3])
  let c := fun i => Change.mk i (.copy 0)
  let j := Job.mk []
  #[j [r 0],j [r 1],j [r 2],j [a 0],j [a 2],j [a 3],j [c 2],j [c 3],
    j [r 0,c 2],j [c 2,r 0],j [b],j [b,c 2],j [b,a 1],j [s],j [a 2,a 2],
    ⟨[(0,0)],[a 3]⟩,⟨[(2,2)],[r 1]⟩]

def evaluate (ids : List Nat) : IO Unit := do
  let some js := ids.mapM (fun i => jobs[i]?) | throw (IO.userError "bad job")
  let t := Parallel.finish initial js
  let files := (List.range 4).map fun i => ((t i).rev, (t i).body)
  let acks := (Parallel.reported initial js).map fun (_, a) => (a.wrote, a.items)
  let safe := decide (js.Pairwise Parallel.Independent)
  IO.println (Lean.Json.arr #[Lean.toJson safe, Lean.toJson files, Lean.toJson acks]).compress

open Cases in
def recovery (events : List Nat) : IO Unit := do
  let before := fun (k : Nat) (s : Project) (i : Path) =>
    let event := events[k]?.getD 0
    if (event = 1 ∧ i = 0) ∨ (event = 2 ∧ i = 1) then
      ⟨(s i).rev+1, some [10+k]⟩
    else if event = 3 ∧ i = 0 then ⟨(s i).rev,some [10+k]⟩
    else s i
  let w := {stable with before := before}
  let run := sync.run syncTask w events.length
  let cost := run.total recoveryRate sync.tools
  let status := match run.stop with
    | .done => 0 | .exhausted => 1 | .invalidWorld => 2 | .blocked => 3
  let files := [0,1].map fun i => ((run.final i).rev,(run.final i).body)
  let fees := [cost.tokens,cost.ticks,Cost.retryTokens (ledger recoveryRate [] run.frames)]
  IO.println (Lean.Json.arr #[Lean.toJson status, Lean.toJson (feasible syncTask [w] events.length sync),
    Lean.toJson files,Lean.toJson (Scenarios.receipts run),Lean.toJson fees]).compress

def main : IO Unit := do
  let input ← IO.getStdin
  repeat
    let line ← input.getLine
    if line.isEmpty then break
    let xs : List Nat ← IO.ofExcept (Lean.Json.parse line >>= Lean.fromJson?)
    match xs with
    | 0 :: ids => evaluate ids
    | 3 :: events => recovery events
    | k :: doc =>
      let p : Program := if k = 1 then ⟨.seq 0 66,[.erase 1 64]⟩ else ⟨.seq 1 12,[.fill 0]⟩
      let out := ((Tool.bash p).run ⟨0,doc⟩).map Prod.fst
      IO.println (Lean.toJson out).compress
    | [] => throw (IO.userError "empty probe")
"""


def footprint(job, writes_only):
    writes = {i for op, i in job if op != "g"}
    uses = {i for _, i in job} | {0 for op, _ in job if op == "c"}
    return writes, writes if writes_only else uses


def execute(ids, fault=""):
    jobs = [[(op, int(i)) for op, i in JOBS[idx]] for idx in ids]
    sets = [footprint(j, fault == "writes-only") for j in jobs]
    independent = all(not (w & y or v & x) for (w, x), (v, y) in combinations(sets, 2))
    files, replies = INITIAL.copy(), []
    for job in jobs:
        pending, bits = {}, []
        for op, i in job:
            rev, doc = files[i]
            if op == "g":
                if rev != INITIAL[i][0] and fault != "skip-guard":
                    break
                continue
            if i in pending:
                break
            mask = []
            if op == "r" and doc is not None:
                value = None
            elif op == "a" and doc is None:
                value = [1, 2, 3]
            elif op == "c" and doc is None:
                source = pending.get(0, files[0]) if fault == "read-own-write" else files[0]
                value = source[1]
                if value is None:
                    break
            elif op == "b" and doc == INITIAL[0][1] and (rev == 0 or fault == "ignore-aba"):
                if fault == "strict-only":
                    break
                # In this fixture the first and third requests match on the
                # original image. The middle request searches for missing 9.
                value, mask = [6, 7, 2], [True, False, True]
            else:
                break
            pending[i] = (rev+1, value)
            bits.append([i, mask])
        else:
            for i, cell in pending.items():
                files[i] = cell
            replies.append([True, bits])
            continue
        if fault == "leak-partial":
            for i, cell in pending.items():
                files[i] = cell
        replies.append([False, []])
    return [independent, [[rev, body] for rev, body in files], replies]


def streams():
    for k, start, length, script in ((1, 0, 66, "2,65d"), (2, 1, 12, "s/.*/0/")):
        for i in range(-1, length):
            doc = list(range(start, start+length))
            if i >= 0:
                doc[i] = 999
            # Exit 42 only on a cmp mismatch. A failure to run a command
            # or a stream conversion error must not count as a refusal.
            shell = '''set -eo pipefail
expected=$(seq "$1" "$2")
cmp -s <(printf "%s" "$3") <(printf "%s\\n" "$expected") ||
    { code=$?; if [ "$code" = 1 ]; then exit 42; else exit "$code"; fi; }
printf "%s" "$3" | sed "$4"'''
            body = "".join(f"{x}\n" for x in doc)
            proc = subprocess.run(["bash", "-c", shell, "_", str(start), str(start+length-1),
                                   body, script], capture_output=True, text=True, timeout=10)
            if proc.returncode != (0 if i < 0 else 42) or (i >= 0 and proc.stdout):
                raise RuntimeError((k, i, proc))
            yield [k, *doc], None if i >= 0 else list(map(int, proc.stdout.splitlines()))


def recovery(events, fault=""):
    """The length is also the budget. Each event precedes one requested action."""
    files = [[0, [3]], [0, [1]]]
    acks, seen = [], None
    tokens = ticks = retry = 0
    stop, passed = 1, False
    for k, event in enumerate(events):
        if event == 3 and fault != "reuse-version":
            stop = 2
            break
        if event:
            i = int(event == 2)
            files[i] = [files[i][0] + int(event != 3), [10 + k]]
        ticks += 1
        if acks and acks[-1][0]:
            tokens += 12
            stop, passed = 0, files[0][1] == files[1][1]
            break
        fee = 42 if seen is None else 36
        tokens += fee
        if acks and fault != "drop-retry":
            retry += fee
        if seen is None:
            seen = files.copy()
        else:
            # Revisions protect both the read-only source and the destination.
            wrote = seen[1] == files[1] and (fault == "unguarded-source" or seen[0] == files[0])
            acks.append([wrote])
            if wrote:
                files[1] = [files[1][0]+1, seen[0][1]]
            seen = None
    if fault == "skip-verify" and stop == 1 and acks and acks[-1][0]:
        passed = files[0][1] == files[1][1]
    return [stop, passed, files, acks, [tokens, ticks, retry]]


def main():
    orders = [ids for n in (1, 2, 3) for ids in product(range(len(JOBS)), repeat=n)]
    commands = list(streams())
    worlds = [xs for budget in range(6) for xs in product(range(4), repeat=budget)]
    packets = [[0, *ids] for ids in orders] + [xs for xs, _ in commands] + [[3, *xs] for xs in worlds]
    with TemporaryDirectory() as work:
        probe = Path(work) / "Probe.lean"
        probe.write_text(PROBE, encoding="utf-8")
        data = "".join(json.dumps(xs) + "\n" for xs in packets)
        result = subprocess.run(["lake", "env", "lean", "-DwarningAsError=true", "--run", str(probe)],
                                cwd=ROOT, input=data, text=True, capture_output=True, timeout=120)
    if result.returncode:
        raise RuntimeError((result.stdout[-1200:], result.stderr[-1200:]))
    rows = list(map(json.loads, result.stdout.splitlines()))
    faults = ("writes-only", "skip-guard", "read-own-write", "ignore-aba", "strict-only", "leak-partial")
    mismatches, seen = Counter(), {}
    safe = 0
    for ids, actual in zip(orders, rows[:len(orders)], strict=True):
        expected = execute(ids)
        if actual != expected:
            raise ValueError((ids, expected, actual))
        mismatches.update(f for f in faults if execute(ids, f) != actual)
        independent, files, acks = actual
        if independent and len(ids) > 1:
            safe += 1
            key = tuple(sorted(ids))
            outcome = files, sorted(zip(ids, acks, strict=True))
            if seen.setdefault(key, outcome) != outcome:
                raise ValueError(("schedule divergence", ids))
    offset = len(orders) + len(commands)
    for (packet, expected), actual in zip(commands, rows[len(orders):offset], strict=True):
        if actual != expected:
            raise ValueError((packet, expected, actual))
    controls = ("drop-retry", "skip-verify", "unguarded-source", "reuse-version")
    for events, actual in zip(worlds, rows[offset:], strict=True):
        expected = recovery(events)
        if actual != expected:
            raise ValueError((events, expected, actual))
        mismatches.update(f for f in controls if recovery(events, f) != actual)
    if set(mismatches) != set(faults + controls) or not safe or len(commands) != 80:
        raise ValueError(("coverage", mismatches, safe, len(commands)))
    print(f"{len(orders)} schedules matched, {safe} independent orders across {len(seen)} job sets")
    print("80 Bash stream probes matched including 78 guarded refusals")
    print(f"{len(worlds)} recovery runs matched, including final checks, budgets and retry attribution")
    print("Mutant mismatches", dict(mismatches))


if __name__ == "__main__":
    main()
