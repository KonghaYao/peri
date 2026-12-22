"""After lake build H32.Duel, run python3 -B scripts/edit_duel.py.

Enumerate equal-length binary tasks with an independent Dijkstra search.
Cross-check literal contexts, order and observation constraints, and tags.
Use --quick to sample only the largest joint searches.
"""

import argparse
from collections import Counter
from heapq import heappop, heappush
from itertools import permutations, product
import json
import subprocess


def words(n):
    return ["".join(xs) for xs in product("01", repeat=n)]


def frontier(start, goal, fault=""):
    """Dijkstra over payloads, independent of Lean's intermediate-state enumeration."""
    heap, seen = [(0, start)], set()
    while heap:
        cost, x = heappop(heap)
        if x == goal:
            return cost
        if x in seen:
            continue
        seen.add(x)
        fragments = {x[i:j] for i in range(len(x)) for j in range(i+1, len(x)+1)}
        for old in fragments:
            k = len(old)
            for new, bulk in product(words(k), (False, True)):
                if not bulk and x.find(old) != x.rfind(old) and fault != "first":
                    continue
                y = x.replace(old, new, -1 if bulk else 1)
                if bulk and fault == "overlap":
                    for i in range(len(x)):
                        if x.startswith(old, i):
                            y = y[:i] + new + y[i+k:]
                if y not in seen and all(b in (a, c) for a, b, c in zip(x, y, goal, strict=True)):
                    heappush(heap, (cost + 12 + 20*k + 2*bulk, y))
    raise RuntimeError("whole document should always be available")


def single_literal(x, z):
    """All nonempty old strings and every replacement of the required length."""
    costs = []
    for k in range(1, len(x)+1):
        length = len(z) - len(x) + k
        if length < 0:
            continue
        for old in words(k):
            if x.find(old) < 0 or x.find(old) != x.rfind(old):
                continue
            for new in words(length):
                if x.replace(old, new, 1) == z:
                    costs.append(12 + sum(1 + 7*int(c) for c in old + new))
    return min(costs, default=-1)


def context(x, i, j, new, both):
    goal = x[:i] + new + x[j:]
    costs = []
    for lo in range(i+1):
        for hi in range(j, (len(x) if both else j)+1):
            old = x[lo:hi]
            put = x[lo:i] + new + x[j:hi]
            if old and x.index(old) == x.rindex(old) and x.replace(old, put) == goal:
                costs.append(12 + sum(1 + 7*int(c) for c in old + put))
    return min(costs, default=-1)


def schedule(x, z, sites, observe):
    """Cut by a bit mask, permute, then require every observation in order."""
    prices = []
    for mask in range(1 << (len(sites)-1)):
        cuts = [0] + [i for i in range(1, len(sites)) if mask >> (i-1) & 1] + [len(sites)]
        spans = [(sites[l], sites[r-1]+1) for l, r in zip(cuts, cuts[1:])]
        for order in permutations(spans):
            y, pending = x, iter(observe)
            wanted = next(pending, None)
            for l, r in order:
                old = x[l:r]
                if y.find(old) < 0 or y.find(old) != y.rfind(old):
                    break
                y = y.replace(old, z[l:r])
                if y == wanted:
                    wanted = next(pending, None)
            else:
                if y == z and wanted is None:
                    prices.append(sum(12 + 20*(r-l) for l, r in spans))
    return min(prices, default=-1)


def text(x):
    return list(map(int, x))


QUICK4 = {("0000", "1100"), ("0000", "1010"), ("0010", "1010"), ("0101", "1010"),
          ("0000", "1111"), ("0011", "1001"), ("1001", "1110"), ("1111", "0101")}


def queries(quick):
    for n in range(5):
        for x, z in product(words(n), repeat=2):
            if not quick or n < 4 or (x, z) in QUICK4:
                mutants = {m: frontier(x, z, m) for m in ("first", "overlap")}
                yield "front", (text(x), text(z)), frontier(x, z), mutants
            sites = [i for i in range(n) if x[i] != z[i]]
            if not sites:
                continue
            jobs = [(text(x[i]), text(z[i])) for i in sites]
            tail = [(text(x[a+1:b]), job) for a, b, job in zip(sites, sites[1:], jobs[1:])]
            plain = schedule(x, z, sites, [])
            observations = [[]]
            if len(sites) > 1:
                observations.append([x[:sites[-1]] + z[sites[-1]:]])
            for obs in observations:
                task = ((text(x), text(z)), list(map(text, obs)))
                yield "sched", (task, (jobs[0], tail)), schedule(x, z, sites, obs), {"skip-observation": plain}

        for x in words(n):
            for i in range(n+1):
                for j in range(i, n+1):
                    new = "1" if i == j else "" if j-i > 1 else str(1-int(x[i]))
                    task = ((text(x[:i]), text(x[i:j])), (text(new), text(x[j:])))
                    for both in (True, False):
                        yield "ctx", (task, both), context(x, i, j, new, both), {}

    docs = [doc for n in range(5) for doc in words(n)]
    for x, z in product(docs, repeat=2):
        yield "singleLiteral", (text(x), text(z)), single_literal(x, z), {}

    for waves in product(([], [0], [1], [0, 1], [1, 0, 1]), repeat=3):
        first = {}
        for i, wave in enumerate(waves):
            for row in wave:
                first.setdefault(row, i)
        ask = 10*len(set(first.values())) + 2*len(first)
        over = sum(10 + 2*len(w) for w in waves if w)
        for rows in (2, 7, 14, 30):
            yield "labels", (rows, waves), min(2*rows, ask), {"double-charge": min(2*rows, over)}


PROBE = """import H32.Duel
import Lean.Data.Json
open H32
abbrev T := List Nat
def ten (_ : Nat) := 10
def front (p : T × T) := Frontier.best ten p.1 p.2
def singleLiteral (p : T × T) := SingleMin.minimum (fun i => 1 + 7*i) p.1 p.2
def ctx (p : ((T × T) × (T × T)) × Bool) :=
  let (((l,a),(b,r)),both) := p
  DualContext.minimum (fun i => 1 + 7*i) ⟨l,a,b,r⟩ both
def sched (p : ((T × T) × List T) × (Schedule.Job × Schedule.Tail)) :=
  let (((x,z),obs),(a,tail)) := p
  Schedule.best (Schedule.bill ten) ⟨x,z,obs⟩ (Schedule.windows a tail)
def labels (p : Nat × Demand.Waves) :=
  some (Demand.best p.1 (Demand.misses [] p.2))
def report {α : Type} [Lean.FromJson α] (f : α → Option Nat) (s : String) : IO Unit := do
  let .ok (xs : List α) := (Lean.Json.parse s).bind Lean.fromJson?
    | throw (IO.userError "invalid input")
  IO.println (xs.map fun x => ((f x).map Int.ofNat).getD (-1))
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--quick", action="store_true", help="sample only the length-4 Frontier pairs")
    tests = sorted(queries(parser.parse_args().quick), key=lambda t: t[0])
    counts = Counter(t[0] for t in tests)
    program = PROBE
    for name in counts:
        data = [args for fn, args, _, _ in tests if fn == name]
        program += f'#eval report {name} "{json.dumps(data)}"\n'
    result = subprocess.run(["lake", "env", "lean", "-DwarningAsError=true", "--stdin"],
                            input=program, capture_output=True, text=True, timeout=120)
    if result.returncode:
        raise RuntimeError(result.stdout + result.stderr)
    batches = [json.loads(line) for line in result.stdout.splitlines()]
    if [len(batch) for batch in batches] != list(counts.values()):
        raise RuntimeError("Lean result counts do not match the query batches")
    actual = [v for batch in batches for v in batch]
    killed = Counter()
    for (name, args, expected, mutants), got in zip(tests, actual, strict=True):
        if got != expected:
            raise RuntimeError(f"{name}{args}: Lean {got}, Python {expected}")
        killed.update(m for m, v in mutants.items() if v != got)
    if set(killed) != {"overlap", "first", "double-charge", "skip-observation"}:
        raise RuntimeError(f"missed negative controls: {killed}")
    print(f"{len(tests)} Lean/Python matches {dict(counts)}. Mutant mismatches {dict(killed)}")


if __name__ == "__main__":
    main()
