"""Differential check for the pure Receive selection inside run_receive_with_budget."""

from itertools import product
from pathlib import Path
from subprocess import run
import sys
from tempfile import TemporaryDirectory

sys.dont_write_bytecode = True
from compare import AGENT, ROOT, extract, observe, replace_once

# Substitute only the ranks and the surrounding types. The comparison,
# policy predicates and selection itself come directly from production.
FIXTURE = r"""
type ExecutionBinding = (usize, usize);
#[derive(PartialEq, Eq)]
enum MessageSource { HookStopIntent, Other }
#[derive(PartialEq, Eq)]
enum MessageActivation {
    ContinueCurrentRun(ExecutionBinding), StopCurrentRun(ExecutionBinding),
    Passive, EnsureProcessing,
}
#[derive(PartialEq, Eq)]
enum MessageRequirement { Required, Optional }
#[derive(PartialEq, Eq)]
enum MessageDisposition { Process, Suppressed, ProjectOnly }
struct MessagePolicy {
    activation: MessageActivation, requirement: MessageRequirement, model_visible: bool,
}
impl MessagePolicy {
@@POLICY@@
}
#[derive(PartialEq, Eq, Clone, Copy)]
struct MessageId(usize);
impl MessageId {
    fn as_uuid(&self) -> usize { self.0 }
}
#[derive(PartialEq, Eq)]
struct MqWatermark { enqueued_at: String, id: MessageId }
@@ORDER@@
struct MqEntry {
    source: MessageSource, policy: MessagePolicy, enqueued_at: String, id: MessageId,
}
@@KEY@@
}
struct Item { entry: MqEntry }

fn item(i: usize, code: char) -> Item {
    use MessageActivation::*;
    use MessageRequirement::*;
    use MessageSource::*;
    let (source, activation, requirement, model_visible) = match code {
        'p' => (Other, Passive, Optional, true),
        'e' => (Other, EnsureProcessing, Required, true),
        'o' => (Other, EnsureProcessing, Optional, true),
        'h' => (Other, EnsureProcessing, Required, false),
        'c' => (Other, ContinueCurrentRun((0, 0)), Required, true),
        's' => (HookStopIntent, StopCurrentRun((0, 0)), Optional, true),
        't' => (HookStopIntent, StopCurrentRun((1, 0)), Optional, true),
        'a' => (HookStopIntent, StopCurrentRun((0, 1)), Optional, true),
        'u' => (Other, StopCurrentRun((0, 0)), Optional, true),
        _ => panic!("unknown row"),
    };
    let policy = MessagePolicy { activation, requirement, model_visible };
    Item { entry: MqEntry {
        source, policy, enqueued_at: (i / 2).to_string(), id: MessageId(i + 1),
    } }
}

fn ids(items: &[Item]) -> String {
    items.iter().map(|x| x.entry.id.0.to_string()).collect::<Vec<_>>().join(",")
}

fn main() {
    for input in std::io::stdin().lines() {
        let line = input.unwrap();
        let mut fields = line.chars();
        assert_eq!(fields.next(), Some('R'));
        let exhausted_after = match fields.next().unwrap() {
            'n' => None,
            '3' => Some(MqWatermark { enqueued_at: "1".into(), id: MessageId(3) }),
            c @ ('0' | '1' | '2' | '9') => Some(MqWatermark {
                enqueued_at: "0".into(), id: MessageId(c.to_digit(10).unwrap() as usize),
            }),
            _ => panic!("unknown watermark"),
        };
        let execution = (0, 0);
        let selected: Vec<Item> = fields.enumerate().map(|(i, c)| item(i, c)).collect();
@@SELECT@@
        println!("R{}|{}|{}|{}", u8::from(stop_requested), ids(&consumed),
                 ids(&deferred), budget_deferred_count);
    }
}
"""

MUTATIONS = (
    ("strict", "watermark() > *watermark", "watermark() >= *watermark"),
    ("suppressed", "disposition(&execution) !=", "disposition(&execution) =="),
    ("cut", "split_off(cut)", "split_off(cut.saturating_sub(1))"),
    ("count", ".filter(|item| item.entry.policy.ensures_processing())", ".filter(|_| true)"),
)


def fixture():
    session = ROOT.parents[1] / "peri-acp-types/src/session"
    parts = {
        "SELECT": extract(AGENT / "agent/stages/receive.rs", "    let stop_requested = selected.iter().any(",
                          "    // MQ 原子移交直接写存储", "selection"),
        "POLICY": extract(session / "message_policy.rs", "    pub fn disposition(",
                          "    #[must_use]\n    pub fn notifies_execution(", "policy"),
        "KEY": extract(session / "mq.rs", "impl MqEntry {", "    /// 控制面判定所需的轻量投影", "key"),
        "ORDER": extract(session / "mq.rs", "impl PartialOrd for MqWatermark {", "/// 关闭结算要写入历史", "order"),
    }
    text = FIXTURE
    for name, code in parts.items():
        text = replace_once(text, f"@@{name}@@", code)
    return text


def main():
    source = fixture()
    cases = [f"R{mark}{''.join(types)}"
             for size in range(4) for mark in "n01239" for types in product("peohcstau", repeat=size)]
    if len(set(cases)) != 4920 or len(cases) != 4920:
        raise ValueError("Expected 4,920 distinct Receive cases")
    run(["lake", "build", "H25.ReceiveProbe"], cwd=ROOT, check=True)
    with TemporaryDirectory(prefix="peri-receive-") as d:
        driver = Path(d) / "Run.lean"
        driver.write_text("import H25.ReceiveProbe\ndef main : IO Unit := H25.ReceiveProbe.run\n", encoding="utf-8")
        oracle = observe(["lake", "env", "lean", "--run", driver], cases)
        anchors = {
            "Rn": "R0|||0",
            "Rne": "R0|1||0",
            "R1eep": "R0|1|2,3|1",
            "R9eee": "R0|1,2|3|1",
            "R0epe": "R0||1,2,3|2",
            "R0es": "R1|1,2||0",
            "R0et": "R0||1,2|1",
            "R0ea": "R0||1,2|1",
            "R0ohc": "R0|1,2,3||0",
            "R0eu": "R0||1,2|1",
        }
        observations = dict(zip(cases, oracle))
        for row, expected in anchors.items():
            if observations.get(row) != expected:
                raise ValueError(f"Receive anchor {row}: expected {expected}, got {observations.get(row)}")

        def diffs(code):
            src, exe = Path(d) / "receive.rs", Path(d) / "receive"
            src.write_text(code, encoding="utf-8")
            run(["rustc", "--edition=2021", "-Dwarnings", src, "-o", exe], check=True, timeout=90)
            actual = observe([exe], cases)
            return [(row, ref, got) for row, ref, got in zip(cases, oracle, actual) if ref != got]

        errors = diffs(source)
        if errors:
            raise ValueError(f"{len(errors)} differences, first (input, Lean, Rust): {errors[0]!r}")
        for name, old, new in MUTATIONS:
            errors = diffs(replace_once(source, old, new))
            if not errors:
                raise ValueError(f"Missed Receive mutation {name}")
            print(f"Detected {name} ({len(errors)} rows), first (input, Lean, Rust): {errors[0]!r}")
    print(f"H25: {len(cases)} Receive selections, 0 differences, {len(MUTATIONS)} mutations detected")


if __name__ == "__main__":
    main()
