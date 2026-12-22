"""Run lake build H32.AnchorShift H32.BlockShift H32.Shift, then python3 -B scripts/edit_shift.py.

Each probe independently replays stale requests against a single live image.
Python keeps private object identities across edits. Lean receives plain values
and task indices, never the reference outcomes. Counts describe generated cases.
"""

import json
import subprocess
from collections import Counter
from functools import cache
from itertools import product
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[1]
PROBE = """
import H32.AnchorShift
import H32.BlockShift
import H32.Shift
import Lean.Data.Json
open H32

def main : IO Unit := do
  let input ← IO.getStdin
  repeat
    let line ← input.getLine
    if line.isEmpty then break
    let packet : List (List Nat) ← IO.ofExcept (Lean.Json.parse line >>= Lean.fromJson?)
    match packet with
    | [[0],p,q,tail,xs,old] =>
      let post := Schedule.step (q ++ tail) (old, 9 :: old.drop 1)
      let trail := AnchorShift.serial p q tail ⟨1,q ++ tail⟩ xs
      let refresh := [AnchorShift.refreshes .content p q tail xs,
                      AnchorShift.refreshes .coordinate p q tail xs]
      IO.println [AnchorShift.counts p q tail xs, AnchorShift.tally trail, refresh,
                  [(BlockShift.clear q old).toNat], post.getD []]
    | [1,n] :: first :: later => IO.println [Shift.minimum n first later]
    | _ => throw (IO.userError "bad probe")
"""


def documents(alphabet, lo, hi):
    for n in range(lo, hi + 1):
        for symbols in product(range(alphabet), repeat=n):
            yield bytes(symbols)


def replay(kind, doc, start, offsets, edits):
    """No refresh between prefix splices. All requests use the initial read."""
    initial = [(object(), x) for x in doc]
    rows = initial.copy()
    for pos, delete, insert in edits:
        rows[pos:pos + delete] = [(object(), x) for x in insert]
        cut = len(rows) - len(doc) + start
        if cut < 0 or rows[cut:] != initial[start:]:
            raise ValueError("invalid prefix edit")
        correct = rejected = wrong = 0
        content = coordinate = 0
        by_owner = {owner: (i, val) for i, (owner, val) in enumerate(rows)}
        work = rows.copy()
        for offset in offsets:
            i = start + offset
            owner, old = initial[i]
            moved = by_owner[owner]
            content += moved[1] != old
            coordinate += moved != (i, old)
            if i >= len(work) or work[i][1] != old:
                rejected += 1
                continue
            if work[i][0] is owner:
                correct += 1
            else:
                wrong += 1
            work[i] = (work[i][0], old + 1)
        current = bytes(x for _, x in rows)
        packet = [list(doc[:start]), list(current[:cut]), list(doc[start:]),
                  list(offsets), list(doc[start:start + 2])]
        yield kind, [[0], *packet], [correct, rejected, wrong], [content, coordinate]


def cases():
    # All originally unique two-row windows, all insertions at or before them.
    for doc in documents(3, 2, 6):
        for i in range(len(doc) - 1):
            old = doc[i:i+2]
            if doc.find(old) != doc.rfind(old):
                continue
            for j, x in product(range(i+1), range(3)):
                yield from replay("insert", doc, i, [0], [(j, 0, [x])])

    prefixes = list(documents(2, 0, 2))
    for p, q in product(prefixes, repeat=2):
        for tail in documents(2, 2, 5):
            kind = "grow" if len(p) < len(q) else "shrink" if len(p) > len(q) else "same"
            yield from replay(kind, p + tail, len(p), range(len(tail)), [(0, len(p), q)])

    # Net offsets +2, +1, -1, 0. The final prefix differs even after realignment.
    for doc in documents(3, 6, 6):
        yield from replay("chain", doc, 2, [0, 2, 3], [
            (1, 0, [doc[2], doc[3]]), (0, 1, []), (1, 2, []), (1, 0, [3]),
        ])

    # Damaged literal. Its sole surviving match, if any, may be elsewhere.
    for q in ([0, 3, 0, 2], [0, 3, 0, 1]):
        yield "damage", [[0], [0, 1, 0, 2], q, [], [], [0, 1]], [0, 0, 0], [0, 0]


def reference(packet, counts, refresh):
    _, p, q, tail, xs, old = packet
    live = bytes(q + tail)
    key = bytes(old)
    unique = live.find(key) >= 0 and live.find(key) == live.rfind(key)
    first = list(live.replace(key, b"\x09" + key[1:], 1)) if key in live else []
    post = first if unique else []
    # Only starts before the intended block can be introduced by the prefix.
    clear = (bytes(q) + key).find(key) == len(q)
    ok, rejected, wrong = counts
    mutants = {
        "trust-contents": [ok + wrong, rejected, 0] != counts,
        "reject-all-shifts": len(p) != len(q) and counts != [0, len(xs), 0],
        "invalidate-on-any-change": p != q and counts != [0, len(xs), 0],
        "first-hit": first != post,
        "non-overlap": (first if live.count(key) == 1 else []) != post,
        "ignore-crossing": (key not in bytes(q)) != clear,
    }
    # The replacement always starts with a fresh symbol, so [] denotes refusal.
    # Different stale coordinates cannot affect one another's checks.
    return [counts, counts, refresh, [int(clear)], post], mutants


def subsets(xs):
    for mask in product([False, True], repeat=len(xs)):
        yield frozenset(x for x, selected in zip(xs, mask) if selected)


@cache
def purchases(xs):
    """Enumerate every partition by choosing who shares the first label's call."""
    if not xs:
        return (0,)
    rest = xs - {min(xs)}
    return tuple(10 + 2*(1 + len(group)) + cost
                 for group in subsets(rest) for cost in purchases(rest - group))


def price_cases():
    for n in (0, 1, 2, 3, 6, 7, 8, 12):
        waves = list(subsets(range(min(3, n))))
        for length in range(1, 5):
            for first, *later in product(waves, repeat=length):
                choices = [(*purchases(first), 2*n)] + [purchases(w) for w in later]
                best = min(map(sum, product(*choices)))
                # Wrongly carry labels across shifts, or attach them to phantom reads.
                held, asks = first, min(purchases(first))
                for wave in later:
                    asks += min(purchases(wave - held))
                    held |= wave
                mutants = {
                    "reuse-expired": min(2*n, asks) != best,
                    "offer-again": sum(min(2*n, min(cs)) for cs in choices) != best,
                }
                yield [[1, n], sorted(first), *map(sorted, later)], [best], mutants


def run(packets):
    data = "".join(json.dumps(t, separators=(",", ":")) + "\n" for t in packets)
    with TemporaryDirectory() as tmp:
        probe = Path(tmp) / "Shift.lean"
        probe.write_text(PROBE, encoding="utf-8")
        result = subprocess.run(["lake", "env", "lean", "-DwarningAsError=true", "--run", str(probe)],
                                cwd=ROOT, input=data, text=True, capture_output=True, timeout=180)
    if result.returncode:
        raise RuntimeError((result.stderr[-1200:], result.stdout[-1200:]))
    return result.stdout.splitlines()


def classify(packet, result):
    """Score against the original two-row block at its surviving location."""
    _, _, q, tail, _, _ = packet
    counts, *_, post = result
    labels = ["row-ok", "row-rejected", "row-wrong"]
    if counts not in ([0, 0, 1], [0, 1, 0]) or (post and post != q + [9] + tail[1:]):
        raise ValueError(("unexpected insertion outcome", packet, result))
    return ("literal-ok" if post else "literal-rejected", labels[counts.index(1)])


def main():
    tests = [(kind, packet, *reference(packet, counts, refresh))
             for kind, packet, counts, refresh in cases()]
    tests.extend(("prices", *test) for test in price_cases())
    divergence = Counter()
    outcomes = Counter()
    totals = Counter()
    rows = run(test[1] for test in tests)
    for (kind, packet, expected, mutants), row in zip(tests, rows, strict=True):
        actual = json.loads(row)
        if actual != expected:
            raise ValueError((kind, packet, expected, actual))
        divergence.update(mutants)
        totals[kind] += 1
        if kind == "insert":
            outcomes[classify(packet, actual)] += 1
    expected_totals = dict(insert=28017, grow=840, shrink=840, same=1260,
                           chain=2916, damage=2, prices=23774)
    if totals != expected_totals or outcomes["literal-ok", "row-wrong"] != 7050:
        raise ValueError(("coverage regression", totals, outcomes))
    if len(divergence) != 8 or not all(divergence.values()):
        raise ValueError(("undetected negative control", divergence))
    print(f"{len(tests)} Lean/Python matches {dict(totals)}")
    print("Insertion outcomes", dict(outcomes))
    print("Mutant mismatches", dict(divergence))


if __name__ == "__main__":
    main()
