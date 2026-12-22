"""Check strict and partial batches and Peri.run against independent byte operations.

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
import H32.Partial
open H32 H32.Splice H32.BatchResolve H32.BatchCommit

-- A missing middle item must not stop the scan or shift the last lookup.
#guard Partial.mask [1,2,3] 0 [([1],[8,8]),([9],[0]),([3],[7])] == [true,false,true]
#guard Partial.publish ⟨7,[1,2,3]⟩ ⟨7,[1,2,3]⟩ [([1],[8,8]),([9],[0]),([3],[7])] ==
  some ⟨8,[8,8,2,7]⟩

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
  -- The partial control re-searches each intermediate image.
  let rescan := req.foldl (fun x e => (prepare x [e]).getD x) doc
  let partialAt := fun live => image (Partial.publish base live req)
  let receiptAt := fun live => (Partial.receipt base live req).map Bool.toNat
  IO.println [[i], image (p.map (Snapshot.mk 0)), image (publish base base p),
              obs base before, obs base after, obs base reply,
              obs (advance base before) reply, obs (advance base after) reply,
              obs other reply, obs aba reply, obs malformed reply,
              serial.commits :: serial.file, image ignoreRev, image ignoreDoc, image unsafePrefix,
              (Partial.mask doc 0 req).map Bool.toNat, partialAt base, partialAt other,
              partialAt aba, partialAt malformed, receiptAt base, receiptAt other, rescan]

def main : IO Unit := do
  -- All pass/fail patterns on eight independent windows, including several
  -- misses in one batch and length changes before subsequent windows.
  let base : Snapshot := ⟨7, List.range 8⟩
  for bits in [:256] do
    let pass := fun i => bits.testBit i
    let req := base.doc.map fun i => ([if pass i then i else 9], [8,i])
    let out := base.doc.flatMap fun i => if pass i then [8,i] else [i]
    let target := if bits == 0 then none else some (Snapshot.mk 8 out)
    unless Partial.receipt base base req == base.doc.map pass &&
        Partial.publish base base req == target do
      throw (IO.userError s!"incorrect subset for {bits}")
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
    mask = []
    pos = 0
    output = bytearray()
    for old, new in req:
        start = doc.find(old)
        mask.append(int(bool(old) and start >= pos and start == doc.rfind(old)))
        if not mask[-1]:
            continue
        output.extend(doc[pos:start])
        output.extend(new)
        pos = start + len(old)
    return mask, bytes(output) + doc[pos:]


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
    mask, result = oracle(doc, req)
    ok = bool(mask) and all(mask)
    live = [8, *result] if ok else [7, *doc]
    reply = [2 if ok else 1, *live]
    fallback = result if ok else oracle(doc, req[:1])[1]
    rescan = doc
    for op in req:
        rescan = oracle(rescan, [op])[1]
    return [
        [i], [0, *result] if ok else [], live if ok else [],
        [0, 7, *doc], [0, *live], reply, reply, [1, *live],
        [1, 8, 33, *doc], [1, 9, *doc], [1, 7, 33, *doc],
        serial(doc, req),
        [10, *result] if ok else [], [8, *result] if ok else [],
        [8, *fallback] if mask and mask[0] else [],
        mask, [8, *result] if any(mask) else [], [], [], [], mask, [0] * len(req), list(rescan),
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
    mixed = resumed = rescanned = 0
    same = missed = missed_same = different = 0
    mutants = [0, 0, 0]
    changed = [0, 0, 0]
    for i, ((doc, req), row) in enumerate(zip(inputs, rows, strict=True)):
        actual = json.loads(row)
        want = expected(i, doc, req)
        if actual != want:
            raise ValueError((doc, req, actual, want))
        prepared, committed, sequential = actual[1], actual[2], actual[11]
        mask, partial, *_, rescan = actual[15:]
        if partial and not committed:
            mixed += 1
            resumed += 1 in mask[mask.index(0) + 1:]
        rescanned += rescan != (partial[1:] if partial else list(doc))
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
        for j, control in enumerate(actual[12:15]):
            # Both ordinary stale attempts refused. The prefix control
            # compares to an actual uncontended publication (possibly none).
            mutants[j] += control != ([] if j < 2 else committed)
    if not all([same, missed, different, serial_only, overlaps, *mutants, resumed, rescanned]):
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
    print(f"Partial publication: {mixed} mixed batches, {resumed} with a pass after a failure. "
          f"Re-searching intermediate images changed {rescanned} final images across all cases.")
    if args.peri:
        rust_check(inputs)


if __name__ == "__main__":
    main()
