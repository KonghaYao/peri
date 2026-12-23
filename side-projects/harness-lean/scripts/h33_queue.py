"""Recheck H07 with canonical result delivery and selective blocking, Python 3.10+."""

from hashlib import sha256
import json
from pathlib import Path
import subprocess
import tempfile

from intake import ROOT, extract
from mq_recovery import (
    A, APPEND, BEGIN, EARLY, ENQUEUE, FACT, LATE, LOCAL, MQ, POLICY, REMOVE, ROW, THREAD, connect, expect,
    initialize, literal, payload, read, run,
)

AGENT = ROOT.parents[1] / "peri-agent/src"

# Only the outer environment is replaced. The owning state and all mailbox
# methods (including receipt and scope handling) are the actual Rust source.
STUBS = r"""
#![allow(unused_variables, dead_code)]
use std::{collections::HashMap, sync::Arc};
#[derive(Clone, Copy, PartialEq)] pub enum MessageSource { McpNotification, ShellComplete }
#[derive(Clone, Debug)] pub struct TrustedSystemReminder { source: (&'static str,), kind: &'static str }
impl TrustedSystemReminder { fn as_reminder(&self)->&Self { self } }
type MessageId = usize;
fn reminder_fingerprint(r: &TrustedSystemReminder, _: &MessageSource) -> String { r.kind.into() }
fn task_identity(_: &TrustedSystemReminder) -> (String,Option<String>) { ("fixture".into(), None) }
struct Mutex<T>(std::cell::RefCell<T>);
impl<T> Mutex<T> {
    fn new(v:T)->Self {Self(std::cell::RefCell::new(v))}
    fn lock(&self)->std::cell::RefMut<'_, T> { self.0.borrow_mut() }
}
mod watch {
    pub struct Sender<T>(T);
    pub type Receiver<T> = T;
    pub fn channel<T>(t:T)->(Sender<T>,()){(Sender(t),())}
    impl<T:Copy> Sender<T> {
        pub fn send_replace(&self, _:T){}
        pub fn subscribe(&self)->T{self.0}
    }
}
mod tracing {
    macro_rules! quiet { ($($t:tt)*) => {}; }
    pub(crate) use quiet as info;
    pub(crate) use quiet as warn;
}
"""

PROBE = r"""
struct Context<'a> { session: Session<'a> }
struct Session<'a> { async_result_mailbox: &'a AsyncResultMailbox, transcript: Transcript }
struct Transcript;
impl Transcript {
    fn write(&self) -> &Self { self }
    fn append(&self, _: Empty) { panic!("empty reply was appended") }
}
struct Empty;
impl Empty { fn message_content(&self) -> &str { "" } }
struct Input { receipt: Option<RequestReceipt> }
fn act(box_: &AsyncResultMailbox, input: Input) {
    let ctx = Context { session: Session { async_result_mailbox: box_, transcript: Transcript } };
    let ai_msg = Empty;
ACT_BODY
}
fn main() {
    for n in 0..512usize {
        let box_ = AsyncResultMailbox::default();
        if n & 16 != 0 { box_.suspend_scope("stop"); }
        for id in [1,2] {
            let (source, kind) = if id == 1 && n & 64 != 0 {
                (MessageSource::McpNotification, "alert_matched")
            } else { (MessageSource::ShellComplete, "done") };
            let r = TrustedSystemReminder { source: ("monitor",), kind };
            if n & 256 != 0 { box_.accept(id, &r, source).unwrap(); }
            box_.mark_canonical_ready(id, &r, source, None).unwrap();
        }
        let mask = |id: &usize| n & (1 << (*id-1)) != 0;
        let visible: Vec<_> = box_.protected_snapshot().ids().into_iter().filter(mask).collect();
        let receipt = box_.capture_request("7", "r1", &visible);
        if n & 32 != 0 { box_.capture_request("8", "r2", &[2]).unwrap(); }
        let bits = |ids: Vec<usize>| ids.into_iter().fold(0, |v,i| v | 1 << (i-1));
        let before = bits(box_.protected_snapshot().ids());
        match ((n / 4) % 4, &receipt) {
            (1, _) => act(&box_, Input { receipt: receipt.clone() }),
            (2, Some(r)) => { let _ = box_.cover_after_commit(r, None); },
            (3, _) => box_.block_uncovered("act", "failed"),
            _ => (),
        }
        if n & 128 != 0 { box_.resume_scope(); }
        let live = bits(box_.protected_snapshot().ids());
        let phase = |id| {
            use AsyncResultState::*;
            let s = box_.state.lock();
            match s.records.get(&id).map(|r| r.state) {
                None if s.covered.contains_key(&id) => 5,
                None => 0, Some(Ready) => 1, Some(InFlight) => 2, Some(Blocked) => 3,
                Some(Suspended) => 4, _ => panic!("unexpected phase")
            }
        };
        let (x,y) = (phase(1), phase(2));
        let ready = (x==1) as usize + 2 * (y==1) as usize;
        assert_eq!(box_.has_ready(), ready != 0);
        // Diagnostic only. Try the same receipt again *after* recording the
        // actual resulting phases and counts. No production caller assumed.
        let valid = receipt.is_none_or(|r| box_.cover_after_commit(&r, None).is_ok());
        println!("{:?}", [n,x,y,live,ready,before & !live,valid as usize]);
    }
}
"""

LEAN = """
#eval do
  for n in [:512] do
    IO.println [H33.Queue.probe false n, H33.Queue.probe true n]
"""


def rows(command, source=None):
    out = subprocess.run(command, cwd=ROOT, input=source, text=True,
                         stdout=subprocess.PIPE, timeout=120, check=True)
    return [json.loads(line) for line in out.stdout.splitlines()]


def mailbox(tmp):
    rust = (AGENT / "session/async_result_mailbox.rs").read_text(encoding="utf-8")
    code = extract(rust, "/// 运行时会话身份", "fn reminder_fingerprint(",
                   "488e6c1a91fb6e7b1f7ec31897ac99485b21ccc7cf3b119566f815143efa6a45")
    retire = extract(rust, "fn retires_on_cover(", "fn task_identity(",
                     "f5063736dfeec37cc48ef7a3d1948b709410cc3acf783c203d16948bd8bb7802")
    act = extract((AGENT / "agent/stages/act.rs").read_text(encoding="utf-8"),
                  "        let committed = !ai_msg.message_content().is_empty();",
                  "        // 非流式时 emit TextChunk",
                  "e50c359d0248a47aadc6d96a0fa93f6ca30636a70b9cdfd62a14f4345458e9a2")
    src = STUBS + code + retire + PROBE.replace("ACT_BODY", act)
    lean = (ROOT / "H33/Queue.lean").read_text(encoding="utf-8") + LEAN
    cases = rows(["lake", "env", "lean", "-DwarningAsError=true", "--stdin"], lean)
    old, fine = zip(*cases, strict=True)
    expected_ids = list(range(512))

    def validate(results):
        expect([r[0] for r in results], expected_ids, "ordered IDs")
        for r in results:
            if len(r) != 7 or any(type(x) is not int for x in r):
                raise ValueError(f"bad record {r}")

    validate(old)
    validate(fine)

    def compare(text):
        binary = tmp / "mailbox"
        subprocess.run(["rustc", "--edition=2021", "-Dwarnings", "-o", binary, "-"],
                       input=text, cwd=ROOT, text=True, timeout=120, check=True)
        observed = rows([binary])
        validate(observed)
        return [i for i, r in enumerate(observed) if r != fine[i]]

    expect(compare(src), [], "Rust vs refined model")
    for a, b in cases:
        expect((a[3], a[5]), (b[3], b[5]), f"protection and confirmations {a[0]}")
    expect(sha256(json.dumps(cases, separators=(",", ":")).encode()).hexdigest(),
           "28d185b44f5f18a70db7cc0ae1736f642c79c27151535d86efca0ebc9ed31960",
           "review changed original or refined observations")
    for i in [16, 5, 7, 39]:
        print(f"case {i}: original {old[i]} Rust {fine[i]}")
    for j, label, count in [(slice(1, 3), "phase", 152), (4, "ready", 100),
                            (6, "direct receipt replay", 64)]:
        diff = [a[0] for a, b in cases if a[j] != b[j]]
        expect(len(diff), count, label)
        print(f"{label}: {len(diff)}/512 original differences, first {diff[0]}")
    print("protection and confirmations: 512/512 matched. Refined model: 512/512 matched")
    for target, replacement, count in [
        ("let rebuilt_state = if state.suspended", "let rebuilt_state = if false", 40),
        ("self.block_matching(stage, summary, Some(receipt.attempt_id.as_str()));",
         "self.block_matching(stage, summary, None);", 56),
        ("if record.attempt_id.as_deref() != Some(receipt.attempt_id.as_str()) {", "if false {", 80),
    ]:
        expect(src.count(target), 1, target)
        changed = compare(src.replace(target, replacement))
        expect(len(changed), count, f"unexpected mutation response: {target}")
        print(f"mutant {target} changed {len(changed)}/512")


# Feed actual SQL row counts to the remote success/missing classifier. The
# conflict path must never be used in this no-existing-history fixture.
CLASSIFIER = r"""
#![allow(dead_code)]
use std::{future::Future, task::{Context, Poll, Waker}};
#[derive(Clone)] struct Entry { id: usize, payload: usize, plugin_selections: () }
#[derive(Clone,Copy)] enum MqReceiveDisposition { Commit, Suppress }
enum MqReceiveStatus { Suppressed, Missing, Committed, AlreadyPresent, Conflict }
struct Item { entry: Entry, disposition: MqReceiveDisposition }
struct Selection { items: Vec<Item> }
fn label(id: usize) -> String { id.to_string() }
mod sessions { pub mod mq_rows {
    use crate::*;
    pub fn item_outcome(_: usize, status: MqReceiveStatus, row: Option<Entry>) -> usize {
        match (status, row) {
            (MqReceiveStatus::Missing, None) => 0,
            (MqReceiveStatus::Committed, Some(r)) => r.payload,
            _ => panic!("unexpected status")
        }
    }
    pub fn same_payload(_: &str, _: &str)->bool { unreachable!() }
    pub fn payload_json(_: &usize, _: &())->Result<String,()> { unreachable!() }
}}
struct Store;
impl Store {
    async fn read_mq_facts(&self, _: &str)->Result<(Option<(String,String)>,()),()> { unreachable!() }
    async fn classify(&self, selected: usize, counts: [usize;2])->Result<Vec<usize>,()> {
        let thread_id = "thread".to_owned();
        let selection = Selection { items: vec![Item {
            entry: Entry {id: 1, payload: selected, plugin_selections: ()},
            disposition: MqReceiveDisposition::Commit }] };
        let placements = [(Some(0),1)];
CLASSIFY
        Ok(items)
    }
}
fn local(item: Item, entry: Entry, status: MqReceiveStatus) -> Result<usize,()> {
LOCAL_REPLY
fn main() {
    let mut args = std::env::args().skip(1).map(|s| s.parse::<usize>().unwrap());
    let selected = args.next().unwrap();
    let current = args.next().unwrap();
    let counts = [args.next().unwrap(), args.next().unwrap()];
    let f = Store.classify(selected, counts);
    let Poll::Ready(Ok(items)) = std::pin::pin!(f).poll(&mut Context::from_waker(Waker::noop()))
        else { panic!("unexpected read") };
    let entry = |payload| Entry {id: 1, payload, plugin_selections: ()};
    let item = Item { entry: entry(selected), disposition: MqReceiveDisposition::Commit };
    let local_reply = if current == 0 {0} else {
        local(item, entry(current), MqReceiveStatus::Committed).unwrap()
    };
    println!("{:?}", [local_reply, items[0]]);
}
"""


def stamp_controls(tmp):
    branch = extract(read("remote/session_mq.rs"),
                     "        let mut items = Vec::with_capacity(selection.items.len());",
                     "        Ok(MqReceiveOutcome { items })",
                     "1ee5c6f889761dad3c90b7e017bb08d6f97da0623a31fd5fac2327b9c98e779a")
    reply = extract(LOCAL, "        Ok(crate::sessions::mq_rows::item_outcome(\n"
                    "            item.entry.id,\n            status,", "    /// 本地 child 终态结算",
                    "f7106ce2d6f2579c7f6962be2b85bcc77af07820fdc3c76aaa8ea89644c0ce44")
    binary = tmp / "stamps"
    subprocess.run(["rustc", "--edition=2021", "-Dwarnings", "-o", binary, "-"],
                   input=CLASSIFIER.replace("CLASSIFY", branch).replace("LOCAL_REPLY", reply),
                   cwd=ROOT, text=True,
                   timeout=120, check=True)
    lean = (ROOT / "H33/Queue.lean").read_text(encoding="utf-8") + """
#eval do
  for t in [7,8] do
    for b in [1,2] do IO.println [H33.Queue.restamp t b, H33.Queue.copied t b]
"""
    model = rows(["lake", "env", "lean", "-DwarningAsError=true", "--stdin"], lean)
    coarse, fine = zip(*model, strict=True)
    expect(list(coarse), [[1, 1], [2, 2], [0, 0], [0, 0]], "Lean stamp controls")
    return binary, list(coarse), list(fine)


def stamps(tmp):
    binary, coarse, fine = stamp_controls(tmp)
    insert = literal(MQ, "INSERT_MESSAGE_FROM_MQ_SQL")
    refresh = literal(MQ, "REFRESH_THREAD_COUNT_SQL")
    bodies = [None, payload(A), payload(A).replace("test-1", "replacement")]
    local, remote = [], []
    for stamp in EARLY, LATE:
        for body in bodies[1:]:
            path = tmp / f"queue{len(local)}.db"
            initialize(path)
            with connect(path) as db:
                selected = run(db, ROW, A).fetchone()
                expect(selected[:3], (THREAD, A, EARLY), "selection")
                expect(run(db, REMOVE, THREAD, A, EARLY).rowcount, 1, "cancel original")
                expect(run(db, ENQUEUE, THREAD, A, stamp, "prompt", "user_input",
                           POLICY, body, None).rowcount, 1, "replace")
                db.execute(BEGIN)
                # Replay local SQL first. Roll it back to feed the very same state
                # to the remote statement. Only the local success return is Rust.
                actual = run(db, ROW, A).fetchone()
                current = 0
                if actual[:3] == selected[:3]:
                    current = bodies.index(actual[6])
                    expect(run(db, APPEND, A, THREAD, "user", actual[6]).rowcount, 1, "local insert")
                    expect(run(db, REMOVE, THREAD, A, EARLY).rowcount, 1, "local delete")
                stored = run(db, FACT, A).fetchone()
                db.execute("ROLLBACK")
                db.execute(BEGIN)
                writes = run(db, insert, THREAD, A, EARLY, "user").rowcount
                deletes = run(db, REMOVE, THREAD, A, EARLY).rowcount
                run(db, refresh, THREAD, LATE)
                db.execute("COMMIT")
                expect((writes, deletes), (int(stamp == EARLY),) * 2, "handoff")
                fact = run(db, FACT, A).fetchone()
                [pair] = rows([binary, str(bodies.index(selected[6])), str(current),
                               str(writes), str(deletes)])
                local.append([bodies.index(stored[1] if stored else None), pair[0]])
                remote.append([bodies.index(fact[1] if fact else None), pair[1]])
    expect(local, list(coarse), "local SQL and successful Rust reply")
    expect(remote, list(fine), "remote SQL and Rust classification")
    expect([i for i in range(4) if local[i] != remote[i]], [1], "stamp difference")
    print(f"synthetic stamp probes [stored, returned]: local {local}, remote {remote}")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        mailbox(Path(directory))
        stamps(Path(directory))
