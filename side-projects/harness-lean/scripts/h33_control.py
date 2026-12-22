"""Run after lake build H33.Control. Differential probes of RCRA guards, not a live Agent.

Rust slices are selected once, fail closed on drift, and compiled with data
stand-ins. Compare the old definitions first, then H33's guarded refinement.
"""
from hashlib import sha256
from itertools import product
import json
from pathlib import Path
from random import Random
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
AGENT = ROOT.parents[1] / "peri-agent/src"
STAGES = AGENT / "agent/stages"
IDS = ["", "a", "A", " ", "汉", "é", "e\u0301"]
# Modes: normal, missing, rejected, new ID, new name, edited arguments.
MODES = 6


def cases():
    for b in range(6):
        for used in range(b + 1):
            yield [0, b, used, 0]
            if used >= 2:  # previous tool Act, then a defer on the next iteration
                yield [0, b, used, 1]
    for prior, point in product(range(3), range(3)):
        yield [1, prior, point]
    yield [1, 2, 3]  # idle after paying for a steer retry
    for n in range(3):
        for calls in product(range(len(IDS) * MODES), repeat=n):
            yield [2, *calls]
    rng = Random(33)
    for _ in range(1000):
        yield [2, *rng.choices(range(len(IDS) * MODES), k=rng.randint(3, 8))]


def source():
    loop = (STAGES / "react_loop.rs").read_text()
    reason = (STAGES / "reason.rs").read_text()
    box = (AGENT / "session/user_input_mailbox/mailbox.rs").read_text()
    dispatch = (STAGES / "tool_dispatch/tool_dispatcher.rs").read_text()
    execute = (STAGES / "tool_dispatch/execution.rs").read_text()

    def cut(s, first, end):
        if s.count(first) != 1 or s.count(end) != 1:
            raise ValueError(f"Ambiguous or missing Rust boundaries: {first}, {end}")
        return s[s.index(first):s.index(end, s.index(first))]

    fragments = {
        "STATE": cut(loop, "#[derive(Debug, Default)]\npub(super) struct LoopState",
                     "pub(super) async fn enqueue_stream_interruption"),
        "INIT": cut(loop, "let mut loop_state = LoopState::default();", "let mut semantic_iterations"),
        "UPDATE": cut(loop, "loop_state.has_tool_calls = act_out", "*context.async_ctx.unprocessed"),
        "LIMIT": cut(loop, "if deferred_steer.is_empty() && semantic_iterations", "tracing::warn!(\n                    max_iterations"),
        "PAY": cut(loop, "if deferred_steer.is_empty() {", "// ── before_agent hooks"),
        "COMPACT": cut(loop, "// Preserve FIFO", "// ── Compact ──"),
        "AFTER": cut(reason, "input.has_tool_calls && missing.is_some()", "missing.unwrap_or_default()"),
        "GATE": cut(box, "if after_tools {", "debug_assert!(\n            !state.model_request_in_flight"),
        "IDLE": cut(loop, "if receive_out.wake_up_count == 0", "// 竞态保护：退出前再检查一次队列"),
        "IDS": cut(dispatch, "let invalid_ids:", "let mut invocations ="),
        "BAD": cut(dispatch, "if malformed_ids.contains", "            resolution_errors.push((\n                call.clone(),"),
        "IDENTITY": cut(execute, "if modified_call.id !=", 'let reason = "middleware cannot'),
    }
    digest = sha256("\0".join(fragments.values()).encode()).hexdigest()
    if digest != "c24a84c5cfcd7a355cad3e3864b23f3850c80627c3931d2be21860b8bcea060d":
        raise ValueError(f"Rust decisions changed. Review inputs, sites and projection: {digest}")
    source = RUST
    for key, code in fragments.items():
        source = source.replace("@" + key + "@", code)
    return source


RUST = """
@STATE@
struct Receive { wake_up_count: usize, budget_deferred_count: usize }
struct Context { session: Session }
struct Session { user_input_mailbox: Option<Mailbox>, async_result_mailbox: Mailbox, turn: Mailbox }
struct Mailbox;
impl Mailbox {
    fn has_ready(&self) -> bool { false }
    fn advance_step(&self) {}
    fn pending_steer_ids(&self, _: &[usize]) -> Vec<usize> { vec![1] }
    fn selected_steer_ids(&self, _: &(), _: &[usize]) -> Vec<usize> { vec![1] }
    fn admit(&self, after_tools: bool, missing: &[usize]) -> Result<(),Vec<usize>> {
        let state = ();
        @GATE@
        Ok(())
    }
}
struct Call { id: String, name: String, input: usize }
struct Reasoning { tool_calls: Vec<Call> }
pub fn probe(row: &[usize]) -> Vec<usize> {
    let context = Context { session: Session {
        user_input_mailbox: Some(Mailbox), async_result_mailbox: Mailbox, turn: Mailbox }};
    if row[0] == 0 {
        let max_iterations = row[1];
        let mut semantic_iterations = row[2];
        let deferred_steer = vec![1; row[3]];
        @LIMIT@ return vec![0]; }
        @PAY@
        return vec![1,semantic_iterations];
    }
    if row[0] == 1 {
        @INIT@
        if row[1] != 0 {
            let act_out = LoopState { has_tool_calls: row[1] == 2, ..Default::default() };
            @UPDATE@
        }
        return vec![match row[2] {
            0 => {
                let missing = &[];
                let mut deferred_steer = Vec::<usize>::new();
                'rcra: loop {
                    if !deferred_steer.is_empty() { break 1; }
                    @COMPACT@
                    break 0;
                }
            }
            1 => {
                let input = loop_state;
                let missing = Some(&[] as &[usize]);
                Mailbox.admit(@AFTER@ missing.unwrap_or_default()).is_err() as usize
            }
            _ => {
                let receive_out = Receive { wake_up_count: 0, budget_deferred_count: 0 };
                @IDLE@ 1 } else { 0 }
            }
        }];
    }
    let reasoning = Reasoning { tool_calls: row[1..].iter().copied().map(|x|
        Call { id: super::KEYS[x/6].into(), name: "ToolInvoke".into(), input: x%6 }).collect() };
    @IDS@
    let mut out = Vec::new();
    for (i,call) in reasoning.tool_calls.iter().enumerate() {
        @BAD@ continue; }
        if call.input == 1 || call.input == 2 { continue; }
        let tool_call = Call {id: call.id.clone(), name: "Read".into(), input:i};
        let modified_call = Call {
            id: if call.input == 3 {"other".into()} else {call.id.clone()},
            name: if call.input == 4 {"Write".into()} else {"Read".into()},
            input: if call.input == 5 {100+i} else {i} };
        @IDENTITY@ continue; }
        out.push(modified_call.input);
    }
    out
}
"""

LEAN = """
import H33.Control
open AgentKernel
def probe (fine : Bool) (row : List Nat) : List Nat := Id.run do
  if row[0]! == 0 then
    let pc := if row[3]! == 1 then Control.Phase.steer else .receive
    match Control.step row[1]! ⟨pc, row[2]!, row[2]! - row[3]!⟩ .admit with
    | none => return [0]
    | some s => return [1, s.used]
  if row[0]! == 1 then
    return [(H33.Control.probeTools fine row[1]! row[2]!).toNat]
  let keys : List String := @KEYS@
  let calls := row.tail.zipIdx.map fun (x,i) =>
    Dispatch.Call.mk keys[x / 6]! "ToolInvoke" (toString i)
  let mode := fun (c : Dispatch.Call) => row[c.args.toNat! + 1]! % 6
  let resolve : Dispatch.Catalog := fun c =>
    if mode c == 1 then none else some ⟨"builtin", "Read"⟩
  let permit : Dispatch.Permit := fun c t =>
    if mode c == 2 then none else
    some ⟨if mode c == 3 then "other" else c.id,
          if mode c == 4 then "Write" else t.policyName,
          if mode c == 5 then toString (100 + c.args.toNat!) else c.args⟩
  return (Dispatch.dispatch ⟨resolve, calls, permit⟩).map fun g => g.applied.args.toNat!

def main : IO Unit := do
  let input ← IO.getStdin
  repeat
    let line ← input.getLine
    if line.isEmpty then break
    let row := (line.trim.splitOn " ").map String.toNat!
    IO.println (row[0]! :: probe false row.tail)
    if row[1]! == 1 then IO.println (row[0]! :: probe true row.tail)
    else IO.println [row[0]!]
"""

MUTATIONS = [
    ("semantic_iterations >= max_iterations", "semantic_iterations > max_iterations"),
    ("if deferred_steer.is_empty() {", "if true {"),
    ("if loop_state.has_tool_calls {", "if true {"),
    ("input.has_tool_calls && missing.is_some()", "true"),
    ("&& !loop_state.has_tool_calls", "&& true"),
    ("id.is_empty()", "false"),
    ("count > 1", "count > 2"),
    ("modified_call.id != tool_call.id", "false"),
    ("modified_call.name != tool_call.name", "false"),
]


def main():
    rows = list(cases())
    data = "".join(f"{i} " + " ".join(map(str, row)) + "\n" for i, row in enumerate(rows))
    keys = json.dumps(IDS, ensure_ascii=False)
    base = source()
    variants = [base]
    for old, new in MUTATIONS:
        if base.count(old) != 1:
            raise ValueError(f"Bad mutation anchor {old}")
        variants.append(base.replace(old, new))
    program = f"const KEYS: [&str; {len(IDS)}] = {keys};\n"
    program += "".join(f"mod v{i} {{ {v} }}\n" for i, v in enumerate(variants))
    probes = ",".join(f"v{i}::probe" for i in range(len(variants)))
    program += """
fn main() {
    for line in std::io::stdin().lines() {
        let row: Vec<usize> = line.unwrap().split_whitespace().map(|s|s.parse().unwrap()).collect();
        let variants: &[fn(&[usize])->Vec<usize>] = &[@PROBES@];
        for f in variants {
            let mut out = vec![row[0]];
            out.extend(f(&row[1..]));
            println!("{:?}", out);
        }
    }
}""".replace("@PROBES@", probes)

    def outputs(cmd, n):
        stdout = subprocess.run(cmd, cwd=ROOT, input=data, text=True, check=True,
                                stdout=subprocess.PIPE, timeout=120).stdout
        parsed = [json.loads(line) for line in stdout.splitlines()]
        if [r[0] for r in parsed] != [i for i in range(len(rows)) for _ in range(n)]:
            raise ValueError("Different case identities or lengths")
        return [r[1:] for r in parsed]

    with tempfile.TemporaryDirectory() as tmp:
        lean = Path(tmp) / "Probe.lean"
        lean.write_text(LEAN.replace("@KEYS@", keys))
        models = outputs(["lake", "env", "lean", "-DwarningAsError=true", "--run", lean], 2)
        exe = Path(tmp) / "probe"
        subprocess.run(["rustc", "--edition=2024", "-Awarnings", "-o", exe, "-"],
                       cwd=ROOT, input=program, text=True, check=True, timeout=120)
        matrix = outputs([exe], len(variants))
    model, fine = models[::2], models[1::2]
    rust = matrix[::len(variants)]
    drift = [(row, m, r) for row, m, r in zip(rows, model, rust) if m != r]
    expected = [([1,a,b], [1], [0]) for a,b in [(0,0),(0,1),(1,0),(1,1),(2,2),(2,3)]]
    if drift != expected:
        raise ValueError(f"Recheck exact drift set. Count {len(drift)}, first cases {drift[:8]}")
    for k, row in enumerate(rows):
        if row[0] == 1 and fine[k] != rust[k]:
            raise ValueError(f"Refinement disagreement {row}: {fine[k]} vs {rust[k]}")
    print("Guarded model: 10/10 controls agree")
    for i, (anchor, _) in enumerate(MUTATIONS, 1):
        changed = [k for k, r in enumerate(matrix[i::len(variants)]) if r != rust[k]]
        if not changed:
            raise ValueError(f"Undetected mutant at {anchor}")
        print(f"mutation {anchor}: {len(changed)} changes, first {rows[changed[0]]}")
    print("Known reachability differences (row, Lean, Rust):", drift)
    print("Rows (budget, guards, dispatch):", [sum(x[0] == k for x in rows) for k in range(3)])


if __name__ == "__main__":
    main()
