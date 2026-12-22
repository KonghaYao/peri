"""Cross-check BatchResolve, BatchCommit and Peri.run against independent byte operations.

Run with Python 3.10+ after lake build H32. Optional --peri reuses edit_peri
to run existing Rust snippets on temporary files. No new Rust batch tool.
Reachable interference histories and the malformed image are distinct.
"""

import argparse
from itertools import product
import json
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]

LEAN = """
import H32.BatchResolve
import H32.BatchCommit
import H32.Peri
open H32 H32.Splice H32.BatchResolve H32.BatchCommit

def image : Option Snapshot → List Nat
  | none => []
  | some s => s.rev :: s.doc

def obs (live : Snapshot) (a : Attempt) : List Nat :=
  let s := advance live a
  let ack := match receipt live a with
    | none => 0
    | some false => 1
    | some true => 2
  ack :: s.rev :: s.doc

def probe (i : Nat) (doc : Text) (req : Request) : IO Unit := do
  let base : Snapshot := ⟨7, doc⟩
  let p := prepare doc req
  let reply : Attempt := ⟨base, p, .reply⟩
  let before := {reply with cut := Cut.before}
  let after := {reply with cut := Cut.after}
  -- Two valid competing publications, then a separate impossible state.
  let other := advance base ⟨base, some (33 :: doc), .reply⟩
  let aba := advance other ⟨other, some doc, .reply⟩
  let malformed := {base with doc := other.doc}
  let serial := Peri.run doc (req.map fun e => Peri.Op.write e.1 e.2 false)
  -- Negative controls: silently change the expected revision or image,
  -- or expose a successful prefix when full preparation failed.
  let ignoreRev := publish {base with rev := aba.rev} aba p
  let ignoreDoc := publish {base with doc := malformed.doc} malformed p
  let unsafePrefix := publish base base (p <|> prepare doc (req.take 1))
  IO.println [[i], image (p.map (Snapshot.mk 0)), image (publish base base p),
              obs base before, obs base after, obs base reply,
              obs (advance base before) reply, obs (advance base after) reply,
              obs other reply, obs aba reply, obs malformed reply,
              serial.commits :: serial.file, image ignoreRev, image ignoreDoc, image unsafePrefix]

def main : IO Unit := do
  let docs : List Text := DOCS
  let ops : Request := OPS
  let mut i := 0
  for doc in docs do
    probe i doc []
    i := i+1
    for a in ops do
      probe i doc [a]
      i := i+1
    for a in ops do
      for b in ops do
        probe i doc [a,b]
        i := i+1
"""


def cases():
    def words(bound):
        return [bytes(w) for n in range(bound + 1) for w in product(b"ab", repeat=n)]

    def pairs(req):
        return [(list(old), list(new)) for old, new in req]

    docs = words(4)
    ops = list(product(words(2), [b"", b"a", b"b", b"xy"]))
    program = LEAN.replace("DOCS", str(list(map(list, docs)))).replace("OPS", str(pairs(ops)))
    inputs = [(doc, req) for doc in docs for n in range(3) for req in product(ops, repeat=n)]
    for doc, req in [
        ("abc", (("a", "b"), ("b", "c"), ("c", "d"))),
        ("abc", (("a", "x"), ("b", "x"), ("x", "y"))),
        ("abc", (("a", ""), ("b", ""), ("c", ""))),
        ("甲\r\n乙\r\n丙", (("甲", "乙"), ("乙", ""), ("丙", "甲甲"))),
        ("abcd", (("a", "ab"), ("b", "ba"), ("c", ""), ("d", "dbc"))),
    ]:
        encoded = tuple((a.encode(), b.encode()) for a, b in req)
        program += f"  probe {len(inputs)} {list(doc.encode())} {pairs(encoded)}\n"
        inputs.append((doc.encode(), encoded))
    return inputs, program


def oracle(doc, req):
    """First/last search sees overlapping hits. Emit unchanged gaps left to right."""
    if not req:
        return None
    pos = 0
    output = bytearray()
    for old, new in req:
        start = doc.find(old)
        if not old or start < pos or start != doc.rfind(old):
            return None
        output.extend(doc[pos:start])
        output.extend(new)
        pos = start + len(old)
    return bytes(output) + doc[pos:]


def steps(doc, req):
    """The old Edit counts disjoint hits. Attempt every operation after rejection."""
    for old, new in req:
        if not old:
            status = 0
        elif doc.count(old) == 0:
            status = 1
        elif doc.count(old) > 1:
            status = 2
        else:
            status = 3
            doc = doc.replace(old, new, 1)
        yield [status, *doc]


def serial(doc, req):
    rows = list(steps(doc, req))
    return [sum(r[0] == 3 for r in rows), *(rows[-1][1:] if rows else doc)]


def rust_check(inputs):
    from edit_peri import run_rust, source

    probes = [(doc, req) for doc, req in inputs if req]
    calls = [(doc.decode(), [(a.decode(), b.decode(), 0) for a, b in req]) for doc, req in probes]
    with tempfile.TemporaryDirectory() as tmp:
        results = run_rust(Path(tmp), source(), calls)
    for (doc, req), (head, *actual) in zip(probes, results, strict=True):
        if actual != list(steps(doc, req)) or head[-1] != serial(doc, req)[0]:
            raise ValueError(("Rust mismatch", doc, req, head, actual))
    print(f"Existing Rust Edit: {len(calls)} sequences, {sum(len(ops) for _, ops in calls)} "
          "steps matched the independent trace.")


def expected(i, doc, req):
    result = oracle(doc, req)
    ok = result is not None
    live = [8, *result] if ok else [7, *doc]
    reply = [2 if ok else 1, *live]
    fallback = result if ok else oracle(doc, req[:1])
    return [
        [i], [0, *result] if ok else [], live if ok else [],
        [0, 7, *doc], [0, *live], reply, reply, [1, *live],
        [1, 8, 33, *doc], [1, 9, *doc], [1, 7, 33, *doc],
        serial(doc, req),
        [10, *result] if ok else [], [8, *result] if ok else [],
        [8, *fallback] if fallback is not None else [],
    ]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--peri", action="store_true", help="also replay current Edit with rustc")
    args = parser.parse_args()
    inputs, program = cases()
    lean = subprocess.run(["lake", "env", "lean", "-DwarningAsError=true", "--stdin", "--run", "-"],
                          input=program, text=True, capture_output=True, cwd=ROOT, timeout=180)
    if lean.returncode:
        raise RuntimeError((lean.stderr, lean.stdout[-1200:]))
    rows = lean.stdout.splitlines()
    if len(rows) != len(inputs):
        raise ValueError(("missing or extra rows", len(rows), len(inputs)))
    accepted = overlaps = serial_only = 0
    same = missed = missed_same = different = 0
    mutants = [0, 0, 0]
    changed = [0, 0, 0]
    for i, ((doc, req), row) in enumerate(zip(inputs, rows, strict=True)):
        actual = json.loads(row)
        want = expected(i, doc, req)
        if actual != want:
            raise ValueError((doc, req, actual, want))
        prepared, committed, sequential = actual[1], actual[2], actual[11]
        accepted += bool(prepared)
        if len(req) > 1:
            if prepared and all(a != b for a, b in req):
                bucket = 1 if sequential[0] < len(req) else (2 if sequential[1:] != prepared[1:] else 0)
                changed[bucket] += 1
            if not prepared:
                serial_only += sequential[0] == len(req)
            elif sequential[0] < len(req):
                missed += 1
                missed_same += sequential[1:] == prepared[1:]
            elif sequential[1:] != prepared[1:]:
                different += 1
            else:
                same += 1
        if len(req) == 1 and not prepared and sequential[0] == 1:
            overlaps += 1
        for j, control in enumerate(actual[12:]):
            # Both ordinary stale attempts refused. The prefix control
            # compares to an actual uncontended publication (possibly none).
            mutants[j] += control != ([] if j < 2 else committed)
    if not all([same, missed, different, serial_only, overlaps, *mutants]):
        raise ValueError("missing witness for an adversarial case")
    print(f"{len(inputs)} cases matched. Accepted {accepted}, "
          f"including {same + missed + different} multi-edit batches.")
    print(f"Serial Peri on accepted multi-edit batches: {same} same, {missed} missed a commit, "
          f"{different} all committed but different image.")
    print(f"Of {missed} incomplete sequences, {missed_same} still matched the final image. "
          f"Final image only: {same + missed_same} equal, {different + missed - missed_same} different.")
    print(f"Peri committed all edits despite batch rejection: {overlaps} overlapping single edits, "
          f"{serial_only} multi-edit requests.")
    print("All pairs change text (same, missing, committed but different):", *changed)
    print("Mutant divergences (ignore revision, ignore image, publish prefix):", *mutants)
    if args.peri:
        rust_check(inputs)


if __name__ == "__main__":
    main()
