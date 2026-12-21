"""Compare the five post-Receive Rust conditions and fresh locals with H25.Simulation."""

from collections import Counter
from hashlib import sha256
from itertools import product
from pathlib import Path
import re
from subprocess import run
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT.parents[1] / "peri-agent/src/agent/stages/react_loop.rs"

# Classify a branch by its body, never by the expression under test.
MARKERS = {
    "return LoopResult::HookStopped": "hook",
    "return LoopResult::SettlementDue": "deadline",
    "break 'rcra;": "probe",
    "MaxIterationsExceeded(": "exceeded",
    "semantic_iterations += 1;": "charge",
}

LEAN = r"""import H25.Simulation
open H25.Simulation

def main : IO Unit := do
  IO.println s!"fresh {fresh.iterations} {fresh.steer.length} {fresh.tools}"
  let stream ← IO.getStdin
  repeat
    let row ← stream.getLine
    if row.isEmpty then break
    let some [b, n, s, w, d, h, e, t, r] :=
        ((row.dropRight 1).splitOn " ").mapM String.toNat?
      | throw (IO.userError "bad gate input")
    let f := { fresh with iterations := n, steer := List.range s, tools := t == 1 }
    let sample : Sample := ⟨h == 1, e == 1, w, d, r == 1⟩
    IO.println (match choose b f sample with
      | .hook => "hook" | .deadline => "deadline" | .probe => "probe"
      | .exceeded => "exceeded" | .charge => "charge" | .reuse => "reuse")
"""

RUST = r"""
use std::io::{self, BufRead};

mod state {
    #[allow(dead_code)]
    @@STATE@@
}
use state::LoopState;

struct Receive { stop_requested: bool, wake_up_count: usize, budget_deferred_count: usize }
struct Context { due: bool, session: Session }
struct Session { async_result_mailbox: Mailbox }
struct Mailbox(bool);
impl Mailbox { fn has_ready(&self) -> bool { self.0 } }
fn settlement_due(c: &Context) -> bool { c.due }

#[allow(unused_mut)]
fn main() {
    @@INIT@@
    let _: &Vec<usize> = &deferred_steer;
    println!("fresh {} {} {}", semantic_iterations, deferred_steer.len(), loop_state.has_tool_calls);
    for line in io::stdin().lock().lines() {
        let row = line.unwrap();
        let v: Vec<usize> = row.split_whitespace().map(|s| s.parse().unwrap()).collect();
        let [max_iterations, semantic_iterations, s, wake_up_count, budget_deferred_count,
             h, e, t, r]: [usize; 9] = v.try_into().unwrap();
        let deferred_steer: Vec<usize> = (0..s).collect();
        let loop_state = LoopState { has_tool_calls: t == 1, ..Default::default() };
        let receive_out = Receive { stop_requested: h == 1, wake_up_count, budget_deferred_count };
        let context = Context { due: e == 1, session: Session { async_result_mailbox: Mailbox(r == 1) } };
        @@GATES@@
        println!("reuse");
    }
}
"""


def single(text, pattern):
    matches = list(re.finditer(pattern, text, re.M | re.S))
    if len(matches) != 1:
        raise ValueError(f"source anchor missing or ambiguous: {pattern!r}")
    return matches[0]


def excerpts():
    text = SOURCE.read_text(encoding="utf-8")
    state = single(text, r"^#\[derive\(Debug, Default\)\]\npub\(super\) struct LoopState \{.*?^\}")[0]
    start = single(text, r"^pub async fn run_react_loop\(").start()
    init = single(text[start:], r"^    let mut loop_state = [^;]+;.*?^    let mut deferred_steer = [^;]+;")[0]
    begin = single(text[start:], r"^            let receive_out = match run_stage\(.*?^            \};").end()
    end = single(text[start:], r"^            if !loop_state\.before_agent_has_run \{").start()
    body = text[start+begin:start+end]
    gates = []
    pos = 0
    # Only these top-level Rust blocks are supported. Reject unexpected code
    # rather than skipping a new condition or reordering the source.
    for m in re.finditer(r"^ {12}(if [^{]+)\{(.*?)^ {12}\}", body, re.M | re.S):
        if re.sub(r"//[^\n]*", "", body[pos:m.start()]).strip():
            raise ValueError("unrecognized code between post-Receive branches")
        label, = [name for marker, name in MARKERS.items() if marker in m[2]]
        line = 1 + text.count("\n", 0, start + begin + m.start(1))
        print(f"{label} {SOURCE.name}:{line} sha256={sha256(m[1].encode()).hexdigest()}")
        gates.append((label, m[1]))
        pos = m.end()
    if sorted(k for k, _ in gates) != sorted(MARKERS.values()) or re.sub(r"//[^\n]*", "", body[pos:]).strip():
        raise ValueError("unexpected post-Receive branch layout")
    return RUST.replace("@@STATE@@", state).replace("@@INIT@@", init), gates


def replace_once(s, old, new):
    if s.count(old) != 1:
        raise ValueError(f"mutation site missing or ambiguous: {old}")
    return s.replace(old, new)


def variants(template, gates):
    def emit(seq):
        steps = [expr + '{ println!("' + label + '"); continue; }' for label, expr in seq]
        return template.replace("@@GATES@@", "\n".join(steps))

    source = emit(gates)
    yield "baseline", source
    yield "priority", emit([gates[1], gates[0], *gates[2:]])
    yield "ready", replace_once(source, "!context.session", "context.session")
    yield "budget", replace_once(source, ">=", ">")
    yield "steer", emit([(label, replace_once(expr, "if ", "if !") if label == "charge" else expr)
                         for label, expr in gates])
    yield "initial", replace_once(source, "0usize", "1usize")


def main():
    cases = [" ".join(map(str, counts + bits))
             for counts in product(range(3), repeat=5)
             for bits in product(range(2), repeat=4)]
    cases_with_seed = ["fresh", *cases]
    payload = ("\n".join(cases) + "\n").encode()

    def observe(argv):
        result = run(argv, cwd=ROOT, input=payload, stdout=-1, check=True, timeout=120)
        lines = result.stdout.decode().splitlines()
        if (len(lines) != len(cases_with_seed) or not re.fullmatch(r"fresh \d+ \d+ (?:true|false)", lines[0])
                or not set(lines[1:]) <= set(MARKERS.values()) | {"reuse"}):
            raise ValueError(f"bad gate output from {argv[0]}")
        return lines

    template, gates = excerpts()
    with TemporaryDirectory(prefix="peri-h25-gates-") as tmp:
        lean = Path(tmp) / "Gates.lean"
        lean.write_text(LEAN, encoding="utf-8")
        reference = observe(["lake", "env", "lean", "-DwarningAsError=true", "--run", lean])
        if set(reference[1:]) != set(MARKERS.values()) | {"reuse"}:
            raise ValueError("input grid misses a gate")
        print(reference[0], dict(Counter(reference[1:])))
        src = Path(tmp) / "gates.rs"
        exe = Path(tmp) / "gates"
        for name, code in variants(template, gates):
            src.write_text(code, encoding="utf-8")
            run(["rustc", "--edition=2021", "-Dwarnings", src, "-o", exe], cwd=ROOT, check=True, timeout=90)
            actual = observe([exe])
            errors = [(row, a, b) for row, a, b in zip(cases_with_seed, reference, actual) if a != b]
            if name == "baseline":
                if errors:
                    raise ValueError(f"gate mismatch (input, Lean, Rust): {errors[0]}")
                print(f"H25: {len(cases)} gates + fresh locals, 0 differences")
            elif not errors:
                raise ValueError(f"missed mutation {name}")
            else:
                print(f"Detected {name} ({len(errors)} rows), first (input, Lean, Rust): {errors[0]}")


if __name__ == "__main__":
    main()
