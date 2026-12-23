"""Compare the selected-page decision in Rust and Lean, before any database I/O.

Run after lake build AgentKernel.Intake. Needs Python 3.10+ and rustc.
The input rows are already eligible, sorted and inside one selection limit.
"""

from hashlib import sha256
import json
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SESSION = ROOT.parents[1] / "peri-acp-types/src/session"
RECEIVE = ROOT.parents[1] / "peri-agent/src/agent/stages/receive.rs"


def extract(text, start, end, digest):
    if text.count(start) != 1 or (end and text.count(end) != 1):
        raise ValueError(f"missing or ambiguous Rust boundary at {start}")
    part = text[text.index(start):text.index(end) if end else None]
    if sha256(part.encode()).hexdigest() != digest:
        raise ValueError(f"review changed Rust selection at {start}")
    return part


def source():
    policy = (SESSION / "message_policy.rs").read_text(encoding="utf-8")
    queue = (SESSION / "message_queue/message_queue.rs").read_text(encoding="utf-8")
    receive = RECEIVE.read_text(encoding="utf-8")
    methods = extract(policy, "impl MessagePolicy {", None,
                      "3728e894045e8bd32524d359656b12b97a451c6b47bab4acd316518fb4bf0c22")
    wake = extract(queue, "fn is_wake_only(entry:", "/// 一次 Receive 的运行期许可。",
                   "eb26f34e3bb9f22e519075ee67e2727dfb522cfe53d620920d00b08497bff2d7")
    disposition = extract(queue, "            let disposition = match entry.policy.",
                          "            if items.len() >= RECEIVE_BATCH_LIMIT",
                          "92fbc23854cc2b8ee598d02752821286b367c36d83cf08ec5800dca1c1b8eee3")
    select = extract(receive, "    let stop_requested = selected.iter()",
                     "    // MQ 原子移交直接写存储",
                     "58ae235a8a6f38b05bc08a9c1897236efe4cd9f426a8f0ea89e013566cacf265")
    return (RUST.replace("METHODS", methods).replace("WAKE", wake)
            .replace("DISPOSITION", disposition).replace("SELECT", select))


# Stand-ins for domain data only. IDs and timestamps are ranks. The compared
# policy, wake-only predicate, storage disposition and cut are source slices.
RUST = """
type ExecutionBinding = u8;
#[derive(PartialEq)] enum MessageRequirement { Required, Optional }
#[derive(PartialEq)] enum MessageActivation {
    Passive, EnsureProcessing, StopCurrentRun(u8), ContinueCurrentRun(u8)
}
#[derive(PartialEq)] pub enum MessageDisposition { Process, ProjectOnly, Suppressed }
pub struct MessagePolicy {
    requirement: MessageRequirement, activation: MessageActivation, model_visible: bool
}
METHODS
#[derive(PartialEq)] enum MessageSource { HookStopIntent, Other }
#[derive(PartialEq)] enum MessageKind { Prompt, Other }
enum BaseMessage { Human { content: &'static str } }
enum PersistedPayload { Message(BaseMessage) }
enum MqReceiveDisposition { Commit, Suppress }
struct Permit { execution: ExecutionBinding }
struct MqEntry {
    id: usize, source: MessageSource, kind: MessageKind,
    payload: PersistedPayload, policy: MessagePolicy
}
impl MqEntry {
    fn watermark(&self) -> (usize,usize) { (if self.id < 3 { 5 } else { 6 }, self.id) }
}
struct MqReceiveItem { entry: MqEntry, disposition: MqReceiveDisposition }
WAKE
fn run(n: usize, wi: usize) {
    let execution = 7;
    let permit = Permit { execution };
    let exhausted_after = [None, Some((5,0)), Some((5,1)), Some((5,2)), Some((6,3))][wi];
    let mut items = Vec::new();
    for id in 1..=3 {
        let k = n / 5usize.pow((id - 1) as u32) % 5;
        let policy = match k {
            1 => MessagePolicy::passive(),
            2 => MessagePolicy::stop_current_run(execution),
            3 => MessagePolicy::stop_current_run(execution + 1),
            _ => MessagePolicy::ensure_processing(),
        };
        let entry = MqEntry {
            id, policy,
            source: if k == 2 || k == 3 { MessageSource::HookStopIntent } else { MessageSource::Other },
            kind: if k == 4 { MessageKind::Prompt } else { MessageKind::Other },
            payload: PersistedPayload::Message(BaseMessage::Human { content: if k == 4 { "" } else { "x" } }),
        };
DISPOSITION
    }
    let selected = items;
SELECT
    let mut out = vec![n, wi, stop_requested as usize, budget_deferred_count, consumed.len()];
    for item in consumed {
        let (t, id) = item.entry.watermark();
        out.extend([t, id, matches!(item.disposition, MqReceiveDisposition::Suppress) as usize]);
    }
    out.extend(deferred.iter().map(|x| x.entry.id));
    println!("{:?}", out);
}
fn main() { for n in 0..125 { for wi in 0..5 { run(n, wi); } } }
"""

LEAN = """
open AgentKernel
def encode : Delivery.Event → List Nat
  | .tx id (.receive 4 t suppress) _ => [t, id, suppress.toNat]
  | _ => []
def probe (n wi : Nat) :=
  let kind := fun id : Nat => n / 5 ^ (id - 1) % 5
  let xs := [1,2,3].map fun i =>
    let k := kind i
    Receive.Row.mk ⟨if i < 3 then 5 else 6, i⟩ (k == 2 || k == 3) (k == 3) (k == 0 || k == 4)
  let w : Option Receive.Mark := [⟨5,0⟩,⟨5,1⟩,⟨5,2⟩,⟨6,3⟩][wi-1]?.filter (fun _ => wi != 0)
  let choice := Receive.select w xs
  let events := Intake.page 4 {wakeOnly := fun key => kind key.id == 4} w xs
  [n, wi, choice.stop.toNat, choice.count, events.length] ++
    events.flatMap encode ++ choice.deferred.map (fun x => x.key.id)
#eval do
  for n in [:125] do
    for wi in [:5] do IO.println (probe n wi)
"""


def records(args, text=""):
    run = subprocess.run(args, cwd=ROOT, input=text, text=True, stdout=subprocess.PIPE,
                         timeout=120, check=True)
    data = [json.loads(line) for line in run.stdout.splitlines()]
    if [row[:2] for row in data] != [[n, i] for n in range(125) for i in range(5)]:
        raise ValueError("incomplete, reordered or duplicated cases")
    for row in data:
        if len(row) < 5 or any(type(x) is not int for x in row):
            raise ValueError(f"malformed case: {row}")
        size = row[4]
        if size not in range(4) or len(row) != 5 + size * 3 + (3 - size):
            raise ValueError(f"malformed result: {row}")
    return data


def compile_run(src, binary):
    subprocess.run(["rustc", "--edition=2021", "-Dwarnings", "-C", "strip=symbols",
                    "-o", binary, "-"], input=src, text=True, cwd=ROOT, timeout=120, check=True)
    return records([binary])


def compare():
    src = source()
    intake = (ROOT / "AgentKernel/Intake.lean").read_text(encoding="utf-8")
    model = records(["lake", "env", "lean", "-DwarningAsError=true", "--stdin"], intake + LEAN)
    with tempfile.TemporaryDirectory() as tmp:
        binary = Path(tmp) / "intake"
        rust = compile_run(src, binary)
        for a, b in zip(rust, model, strict=True):
            if a != b:
                raise ValueError(f"first mismatch: Rust {a}, Lean {b}")
        # Equality matters exactly when a watermark equals an ensuring row
        # and no current stop in the entire page cancels the cut.
        cut = "watermark() > *watermark"
        if src.count(cut) != 1:
            raise ValueError("missing or ambiguous cut for control")
        mutated = compile_run(src.replace(cut, "watermark() >= *watermark"), binary)
        changed = {(n, i) for (n, i, *a), (_, _, *b) in zip(mutated, model, strict=True) if a != b}
        expected = {(n, i) for n in range(125) for i in (2, 3, 4)
                    if (n // 5 ** (i - 2)) % 5 in (0, 4) and 2 not in (n % 5, n // 5 % 5, n // 25)}
        if changed != expected:
            raise ValueError(f"unexpected control result at {sorted(changed ^ expected)[:1]}")
        print(f"{len(model)} cases matched. Inclusive cut changed exactly {len(changed)} cases.")


if __name__ == "__main__":
    compare()
