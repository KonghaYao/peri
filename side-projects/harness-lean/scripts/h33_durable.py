"""Compare H07.5's cold capture, result gate and effective intent with Rust fragments."""
from contextlib import closing
import hashlib
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile

from durable_stop_sql import statements, unique

BASE = Path(__file__).resolve().parents[1]
ROOT = BASE.parents[1]


def part(path, start, end):
    src = (ROOT / path).read_text(encoding="utf-8")
    if src.count(start) != 1:
        raise ValueError(f"{path}: non-unique anchor {start!r}")
    i = src.index(start)
    return src[i:src.index(end, i) + len(end)]


def fragments():
    util = "peri-agent/src/session/subagent/util.rs"
    acp = "peri-acp/src/"
    return "\n".join([
        "fn load(snapshot: Snapshot) -> Result<Vec<PersistedPayload>, ()> {",
        part(acp + "dispatch/session_load.rs", "let mut payloads = snapshot.inherited.payloads;", "\n}"),
        part(util, "fn last_ai_text<'a>", "\n}"),
        part(util, "pub struct ChildRunReplies {", "\n}"),
        "impl ChildRunReplies {",
        part(util, "pub fn capture_active(", "\n    }"),
        part(util, "fn capture_messages<'a>", "\n    }"),
        part(util, "pub fn latest_active_text(", "\n    }"),
        part(util, "fn latest_new_text<'a>", "\n    }"),
        "}",
        part(acp + "host/prompt/prompt_outcome.rs", "pub(super) fn recovered_child_output(", "\n}"),
        "impl AgentStatus {",
        part("peri-acp-types/src/thread/types.rs", "pub fn is_terminal(", "\n    }"),
        "}",
        part(acp + "host/recovery/coordinator/host_session_recovery.rs",
             "pub(super) fn effective_work_state(", "\n}"),
    ])


# Adapters stand in for decoded messages, the storage read and prompt result.
RUST = r'''
use std::collections::HashSet;
type MessageId = u32;
#[derive(Clone)] enum BaseMessage { Ai { id: u32, text: &'static str }, Other(u32) }
impl BaseMessage {
    fn id(&self) -> u32 { match *self { Self::Ai{id,..} | Self::Other(id) => id } }
    fn content(&self) -> String { match self {
        Self::Ai{text,..} => text.to_string(), Self::Other(_) => String::new() } }
}
#[derive(Clone)] pub struct PersistedPayload(BaseMessage);
impl PersistedPayload {fn as_message(&self) -> Option<&BaseMessage> { Some(&self.0) }}
struct Ancestor { payloads: Vec<PersistedPayload> }
struct Snapshot { inherited: Ancestor, payloads: Vec<PersistedPayload> }
mod executor {
    #[derive(PartialEq)] pub enum PromptStopReason { EndTurn, Cancelled }
    pub struct PromptResult {
        pub failure: Option<()>, pub ok: bool, pub persistence_inconsistent: bool,
        pub execution_binding: Option<()>, pub stop_reason: PromptStopReason,
        pub persisted_payloads: Vec<super::PersistedPayload>,
    }
}
use executor::{PromptResult, PromptStopReason::*};
#[derive(Clone,Copy,Debug)] pub enum WorkState { Idle, Working, Stopped }
enum AgentStatus { Active, Done, Cancelled, Error }
pub struct ThreadMeta { agent_status: AgentStatus, work_state: WorkState }
pub fn run() {
    for (i,work_state) in [WorkState::Idle,WorkState::Working,WorkState::Stopped].into_iter().enumerate() {
        for (j,agent_status) in [AgentStatus::Active,AgentStatus::Done,
                                  AgentStatus::Cancelled,AgentStatus::Error].into_iter().enumerate() {
            println!("intent-{i}-{j},{:?}",effective_work_state(&ThreadMeta{work_state,agent_status}));
        }
    }
    for (k,anc,own,outputs) in [CASES] {
        let before = load(Snapshot{inherited: Ancestor{payloads: anc}, payloads: own}).unwrap();
        let ids = ChildRunReplies::capture_active(&before).prior_ai;
        println!("seen-{k},{}",ids.iter().map(|id| 1u32 << id).sum::<u32>());
        for (j,after) in outputs.iter().enumerate() {
            for n in 0..64 {
                let b = |bit:u32| n & (1 << bit) != 0;
                let captured = b(0).then(|| ChildRunReplies::capture_active(&before));
                let result = PromptResult{ok:b(2), failure:b(3).then_some(()),
                    execution_binding:b(1).then_some(()), persistence_inconsistent:b(4),
                    stop_reason:if b(5) {EndTurn} else {Cancelled}, persisted_payloads:after.clone()};
                println!("output-{k}-{j}-{n},{}",recovered_child_output(captured,&result).unwrap_or_default());
            }
        }
    }
}
'''

LEAN = r'''
open DurableFamily H33.Durable H07.Durable.Admission
open DurableRecovery

def stopName : Stop.Work → String
  | .idle => "idle" | .working => "working" | .stopped => "stopped"

def main : IO Unit := do
  for (w,i) in ([Work.idle, .working, .stopped]).zipIdx do
    for j in [:4] do
      let value := match effective ⟨w, j != 0⟩ with
        | .idle => "Idle" | .working => "Working" | .stopped => "Stopped"
      IO.println s!"intent-{i}-{j},{value}"
  for w in [Stop.Work.idle, .working, .stopped] do
    let state : Stop.State := ⟨w, 1⟩
    let (next, obs) := Stop.step Stop.guarded state .write
    let count := if obs == .accepted then 1 else 0
    IO.println s!"write-{stopName w},{stopName next.work}/{count}"
    for (tag, op) in [("incoming", Stop.Action.incoming), ("settle", .settle)] do
      let updated := (Stop.step Stop.guarded state op).1.work
      IO.println s!"{tag}-{stopName w},{stopName updated}"
  let cases : List (Nat × List Message × List (List Message)) := [CASES]
  for (k,prior,outputs) in cases do
    let mask := fun ids : List Nat => (ids.map (fun id => 2 ^ id)).sum
    IO.println s!"seen-{k},{mask (seen prior)}"
    IO.println s!"loaded-{k},{mask (loadedSeen prior)}"
    for (post,j) in outputs.zipIdx do
      for n in [:64] do
        let b := n.testBit
        let turn : Turn := ⟨b 0, b 1, b 2, b 3, b 4, b 5⟩
        let attempt : Attempt := ⟨prior, post, turn, fun _ => true⟩
        IO.println s!"output-{k}-{j}-{n},{(recovered attempt).getD ""}"
        IO.println s!"flat-{k}-{j}-{n},{(loadedRecovered attempt).getD ""}"
'''


def cases():
    def quote(x):
        return json.dumps(x, ensure_ascii=False)

    def lean(rows):
        return "[" + ",".join(f"⟨{i},{str(anc).lower()},{str(ai).lower()},{str(hidden).lower()},{quote(s.strip())}⟩"
                              for i, anc, ai, hidden, s in rows) + "]"

    def rust(rows):
        def message(i, ai, s):
            body = f"Ai{{id:{i},text:{quote(s)}}}" if ai else f"Other({i})"
            return f"PersistedPayload(BaseMessage::{body})"
        return "vec![" + ",".join(message(i, ai, s) for i, _, ai, _, s in rows) + "]"

    def active(rows):
        return [m for m in rows if not m[3]]

    for k in (0, 1):
        anc = [(1, True, True, bool(k), "archived")]
        own = [(2, False, True, True, "hidden"), (3, False, True, False, "old")]
        draft = (4, False, True, False, "draft")
        prior = anc + own
        posts = [prior, prior + [draft, (5, False, False, False, "user"),
                                 (6, False, True, False, "　 ")],
                 prior + [draft, (7, False, True, False, "\t答复　"), (8, False, True, True, "excluded")],
                 anc + [draft] + own]
        if k:
            posts.append([(1, True, True, False, "archived")] + own)  # break frozen/noRevival
        yield (f"({k},{lean(prior)},[{','.join(map(lean, posts))}])",
               f"({k},{rust(anc)},{rust(active(own))},vec![{','.join(rust(active(p)) for p in posts)}])")


def read(cmd, keys):
    data = subprocess.check_output(cmd, text=True, cwd=BASE, timeout=90).splitlines()
    rows = dict(line.split(",", 1) for line in data)
    if len(rows) != len(data) or rows.keys() != keys:
        raise ValueError(f"unexpected output: {rows.keys() ^ keys}, {len(data)} lines")
    return rows


def sql_check(expected):
    # Active thread, one pending authorization for write. The incoming row
    # requires processing. Settlement is probed with no required pending rows.
    ddl, _, write = statements(ROOT)
    mq = (ROOT / "peri-resources/src/sessions/sqlite_store/session_data/mq.rs").read_text()

    def operation(method):
        body = unique(mq, rf"async fn {method}\(.*?^    }}", method)
        return unique(body, r'sqlx::query\(\s*"([^"]+)"', method + " SQL")

    incoming = operation("maintain_work_intent_on_accept")
    settle = operation("settle_work_state_after_turn_mq")
    with closing(sqlite3.connect(":memory:")) as db:
        db.execute("CREATE TABLE workspaces(id TEXT PRIMARY KEY)")
        db.execute(ddl)
        db.execute("INSERT INTO workspaces VALUES ('w')")
        db.execute("INSERT INTO threads(id,created_at,updated_at,workspace_id) VALUES ('t','0','0','w')")

        def apply(sql, state, count):
            db.execute("UPDATE threads SET work_state = ?", (state,))
            rows = db.execute(sql, {"1": "t"} if "$1" in sql else ("t",)).rowcount
            final, = db.execute("SELECT work_state FROM threads").fetchone()
            return f"{final}/{rows}" if count else final

        for key, want in expected.items():
            tag, state = key.split("-")
            got = apply({"write": write, "incoming": incoming, "settle": settle}[tag], state, tag == "write")
            if got != want:
                raise ValueError(f"{key}: SQL {got}, Lean {want}")
        mutant = write.replace("('idle', 'working')", "('idle', 'working', 'stopped')")
        if apply(mutant, "stopped", True) != "working/1":
            raise ValueError("automatic write mutant did not overwrite Stop")


def main():
    model, fixtures = zip(*cases())
    original = fragments()
    digest = "00c76c4a2fd1e6c6198105e30616e67855691b9e0bb5a95e808ce739192542e6"
    if hashlib.sha256(original.encode()).hexdigest() != digest:
        raise ValueError("recheck Rust fragment changes before refreshing the digest")
    variants = [original]
    for src, change in [('!self.prior_ai.contains', 'self.prior_ai.contains'),
                        ('result.failure.is_some()', 'result.failure.is_none()'),
                        ('meta.agent_status.is_terminal()', '!meta.agent_status.is_terminal()')]:
        if original.count(src) != 1:
            raise ValueError(src)
        variants.append(original.replace(src, change))
    keys = {f"intent-{i}-{j}" for i in range(3) for j in range(4)} | {"seen-0", "seen-1"}
    keys.update(f"output-{k}-{j}-{n}" for k in range(2) for j in range(4+k) for n in range(64))
    refined = {k: k.replace("output-", "flat-") for k in keys if k.startswith("output-")}
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp)
        rust, binary, lean = path / "compare.rs", path / "run", path / "Compare.lean"
        sql_keys = {f"{op}-{w}" for op in ("incoming", "settle", "write") for w in ("idle", "working", "stopped")}
        lean.write_text("import H07.Durable\n" + (BASE / "H33/Durable.lean").read_text() +
                        LEAN.replace("CASES", ",".join(model)))
        expected = read(["lake", "env", "lean", "-DwarningAsError=true", "--run", lean],
                        keys | sql_keys | set(refined.values()) | {"loaded-0", "loaded-1"})
        sql_check({k: expected[k] for k in sql_keys})
        rust_cases = RUST.replace("CASES", ",".join(fixtures))
        for i, code in enumerate(variants):
            rust.write_text("mod probe {\n" + rust_cases + code + "\n}\nfn main(){probe::run()}\n")
            subprocess.run(["rustc", "--edition=2021", "-Dwarnings", rust, "-o", binary], check=True, timeout=90)
            actual = read([binary], keys)
            if i == 0:
                diff = {key: (expected[key], actual[key]) for key in keys if actual[key] != expected[key]}
                if diff != {"seen-1": ("8", "10"), "output-1-4-39": ("archived", "")}:
                    raise ValueError(f"unexpected Lean/Rust differences: {diff}")
                for k in range(2):
                    if actual[f"seen-{k}"] != expected[f"loaded-{k}"]:
                        raise ValueError("cold capture model differs")
                for k, new in refined.items():
                    if actual[k] != expected[new]:
                        raise ValueError(f"revised model differs on {k}")
                if actual["output-1-2-39"] != "答复" or actual["output-0-1-39"] != "draft":
                    raise ValueError("expected nonempty controls")
                baseline = actual
            else:
                target = ("output-0-3-39", "output-1-2-47", "intent-1-1")[i - 1]
                if actual[target] == baseline[target]:
                    raise ValueError(f"mutant {i} survived {target}")
    print("H33 durable: intent 12/12; SQL 9/9; prior IDs 1/2 (loadedSeen 2/2); stable replies 512/512;"
          " outside assumptions 63/64; revised 576/576; mutants killed 4/4")


if __name__ == "__main__":
    main()
