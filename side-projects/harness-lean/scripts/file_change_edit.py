"""After lake build H32.FileChange.Edit, run python3 -B scripts/file_change_edit.py.

Replay seeded synthetic command streams, retaining the last Read across writes.
The mixed command streams stress the file interpreter only. They do not
represent an allowed project strategy. Compare every state, reply and block
replacement against independent byte operations.
"""

import json
import random
import subprocess
from collections import Counter
from itertools import product
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TRACES, STEPS, SEED = 48, 384, 32023
CLAUDE, CODEX, ROW, SNAPSHOT, STRICT, PARTIAL = range(1, 7)
CONTROLS = {
    CLAUDE: "allow first hit",
    CODEX: "require unique hunk",
    ROW: "ignore row tag",
    SNAPSHOT: "ignore base text",
    STRICT: "ignore revision",
    PARTIAL: "require all items",
}

# Each packet is a command header followed by zero or more payload lists.
# Only a Read packet refreshes evidence. Lean receives no expected outcomes.
LEAN = """
import H32.FileChange.Edit
import Lean.Data.Json
open H32.Edit H32.BatchCommit

abbrev Packet := List (List Nat)

def unpack : List Nat → Option (List Nat × List Nat)
  | [] => none
  | n :: data =>
    if n ≤ data.length then some (data.take n, data.drop n) else none

def decode (seen : Snapshot) : Packet → Option Command
  | [[1], [x,y], ctx] => some (.claude ⟨ctx,x,y⟩)
  | [2] :: hs => (hs.mapM fun h => match h with
      | x :: y :: ctx => some (Hunk.mk ctx x y)
      | _ => none).map Command.codex
  | [[3,i,t,v]] => some (.row i t v)
  | [[4,i,v]] => some (.snapshot seen.doc i v)
  | [5] :: xs => (xs.mapM unpack).map (Command.strict seen)
  | [6] :: xs => (xs.mapM unpack).map (Command.batch seen)
  | _ => none

def main : IO Unit := do
  let traces : List (List Packet) ← IO.ofExcept (Lean.Json.parse "DATA" >>= Lean.fromJson?)
  for trace in traces do
    let [doc] :: packets := trace | throw (IO.userError "missing initial read")
    let mut live : Snapshot := ⟨0,doc⟩
    let mut seen := live
    for packet in packets do
      if packet == [[0]] then
        seen := live
      else
        let some q := decode seen packet | throw (IO.userError "invalid packet")
        let ack := H32.Edit.reply live q
        live := after live q
        IO.println [[seen.rev, live.rev, ack.wrote.toNat, ack.toolError.toNat, ack.mixed.toNat],
          live.doc, ack.items.map Bool.toNat]
  let blocks : List Packet ← IO.ofExcept (Lean.Json.parse "BLOCKS" >>= Lean.fromJson?)
  for block in blocks do
    let [src,old,new] := block | throw (IO.userError "invalid block")
    for replaceAll in [false, true] do
      IO.println (Lean.toJson (H32.Frontier.apply src (old,new) replaceAll)).compress
"""


def search(src, hunks, unique):
    """Find exact context and target together. Splice forward without rescanning replacements."""
    if not hunks:
        return None
    out = bytearray()
    cursor = 0
    for old, new, *context in hunks:
        key = bytes(context + [old])
        pos = src.find(key, cursor)
        if pos < 0 or (unique and pos != src.rfind(key, cursor)):
            return None
        target = pos + len(context)
        out.extend(src[cursor:target])
        out.append(new)
        cursor = target + 1
    return bytes(out) + src[cursor:]


def batch(src, pairs, current, strict):
    out = bytearray()
    cursor = 0
    mask = []
    for length, *data in pairs:
        old, new = bytes(data[:length]), bytes(data[length:])
        pos = src.find(old)
        valid = current and length > 0 and pos >= cursor and pos == src.rfind(old)
        mask.append(int(valid))
        if valid:
            out.extend(src[cursor:pos])
            out.extend(new)
            cursor = pos + length
    if not any(mask) or (strict and not all(mask)):
        return None, [0] * len(mask)
    return bytes(out) + src[cursor:], mask


def step(live, seen, packet, mutate=False):
    """A negative control changes one rule only, never the state used by the next step."""
    rev, src = live
    (op, *args), *payload = packet
    mask = []
    if op == CLAUDE:
        post = search(src, [payload[0] + payload[1]], unique=not mutate)
    elif op == CODEX:
        post = search(src, payload, unique=mutate)
    elif op in (ROW, SNAPSHOT):
        i = args[0]
        post = None
        if i < len(src):
            matches = src[i] == args[1] if op == ROW else src == seen[1]
            if matches or mutate:
                post = src[:i] + bytes([args[-1]]) + src[i + 1:]
    elif op in (STRICT, PARTIAL):
        current = src == seen[1] if op == STRICT and mutate else live == seen
        post, bits = batch(src, payload, current, strict=op == STRICT or mutate)
        if op == PARTIAL:
            mask = bits
    else:
        raise ValueError(("unknown command", packet))
    wrote = post is not None
    state = (rev + 1, post) if wrote else live
    flags = [seen[0], state[0], int(wrote), int(not wrote), int(wrote and 0 in mask)]
    return state, [flags, list(state[1]), mask]


def draw(rng, doc, op):
    """Use atoms 1–5 for existing text, 7–8 for misses. Keep documents nonempty."""
    def hunk():
        i = rng.randrange(len(doc))
        old = doc[i] if rng.random() < 0.9 else 8
        new = rng.randrange(1, 6)
        return [old, new, *doc[max(0, i - rng.randrange(3)):i]]

    if op == CLAUDE:
        change = hunk()
        return [[op], change[:2], change[2:]]
    if op == CODEX:
        return [[op]] + [hunk() for _ in range(rng.choice([0, 1, 1, 1, 2, 3]))]
    if op in (ROW, SNAPSHOT):
        i = rng.randrange(len(doc) + 1)
        tag = [doc[i] if i < len(doc) else 7] if op == ROW else []
        return [[op, i, *tag, rng.randrange(1, 6)]]
    pairs = []
    for _ in range(rng.choice([0, 1, 1, 2, 3])):
        i = rng.randrange(len(doc))
        old = list(doc[i:i + rng.choice([0, 1, 1, 2, 3])])
        if rng.random() < 0.15:
            old = [8]
        new = [rng.randrange(1, 6) for _ in range(rng.randrange(1, 3))]
        pairs.append([len(old), *old, *new])
    return [[op], *pairs]


def cases():
    rng = random.Random(SEED)
    traces, expected = [], []
    counts = {op: Counter() for op in CONTROLS}
    for _ in range(TRACES):
        live = seen = (0, bytes([1, 2, 3, 2, 4]))
        trace = [[list(live[1])]]
        for index in range(STEPS):
            if index and rng.random() < 0.29:
                trace.append([[0]])
                seen = live
            op = 1 + index % len(CONTROLS)
            packet = draw(rng, seen[1], op)
            trace.append(packet)
            state, obs = step(live, seen, packet)
            expected.append(obs)
            stats = counts[op]
            stats["calls"] += 1
            stats["writes"] += state != live
            stats["mixed"] += obs[0][-1]
            stats["old"] += seen != live
            stats["old_rejected"] += seen != live and state == live
            stats["divergent"] += obs != step(live, seen, packet, mutate=True)[1]
            live = state
        traces.append(trace)
    return traces, expected, counts


def blocks():
    # Ordinary replacement counts overlapping starts. Replace-all consumes
    # disjoint matches left to right and never rescans inserted text.
    def words(limit):
        return [bytes(xs) for n in range(limit + 1) for xs in product((1, 2), repeat=n)]

    probes, expected = [], []
    overlaps = first_only = 0
    for src, old, new in product(words(5), words(3), (b"", b"\x03", b"\x01\x02", b"\x02\x02\x01")):
        probes.append([list(src), list(old), list(new)])
        found = bool(old) and old in src
        unique = found and src.find(old) == src.rfind(old)
        replaced = src.replace(old, new) if found else None
        expected.extend([list(replaced) if unique else None, list(replaced) if found else None])
        overlaps += found and not unique and src.count(old) == 1
        first_only += found and src.replace(old, new, 1) != replaced
    if not overlaps or not first_only:
        raise ValueError("undetected block control")
    return probes, expected, overlaps, first_only


def compare(traces, expected, probes, literals):
    program = LEAN.replace("DATA", json.dumps(traces, separators=(",", ":")))
    program = program.replace("BLOCKS", json.dumps(probes, separators=(",", ":")))
    result = subprocess.run(
        ["lake", "env", "lean", "-DwarningAsError=true", "--stdin", "--run", "-"],
        cwd=ROOT, input=program, text=True, capture_output=True, timeout=180,
    )
    if result.returncode:
        raise RuntimeError((result.stderr[-1200:], result.stdout[-1200:]))
    lines = result.stdout.splitlines()
    rows, blocks_out = lines[:len(expected)], lines[len(expected):]
    if len(rows) != len(expected) or len(rows) != TRACES * STEPS:
        raise ValueError(("missing or extra steps", len(rows), len(expected)))
    for i, (row, want) in enumerate(zip(rows, expected, strict=True)):
        actual = json.loads(row)
        if actual != want:
            raise ValueError(("trace and step", divmod(i, STEPS), actual, want))
    for i, (row, want) in enumerate(zip(blocks_out, literals, strict=True)):
        if json.loads(row) != want:
            raise ValueError(("block, replace_all", probes[i // 2], i % 2, row, want))


def main():
    traces, expected, counts = cases()
    probes, literals, overlaps, first_only = blocks()
    compare(traces, expected, probes, literals)
    for op, stats in counts.items():
        if not 0 < stats["writes"] < stats["calls"] or not stats["old_rejected"]:
            raise ValueError(("insufficient coverage", op, stats))
        if not stats["divergent"]:
            raise ValueError(("undetected negative control", CONTROLS[op]))
    if not counts[PARTIAL]["mixed"]:
        raise ValueError("no partial publication")
    total = sum(counts.values(), Counter())
    reads = sum(map(len, traces)) - len(expected)
    print(f"{TRACES} traces x {STEPS} edits matched. {reads} reads including initial views.")
    print(f"{total['writes']} writes including {total['mixed']} partial publications, "
          f"{len(expected) - total['writes']} rejected calls, {total['old']} stale views.")
    print(f"{len(literals)} block calls matched. Negative control divergences:")
    print(f"  ignore overlapping matches: {overlaps}")
    print(f"  replace first only: {first_only}")
    for op, name in CONTROLS.items():
        print(f"  {name}: {counts[op]['divergent']}")


if __name__ == "__main__":
    main()
