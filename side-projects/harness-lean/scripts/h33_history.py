"""Differential replay for H07 forward paging, tool IDs and cache placement.

Run after lake build H33.History. Requires Python 3.11+, Rust and the existing
serde_json dependency from Peri's Cargo.lock. No provider or workspace build.
"""
from hashlib import sha256
from itertools import product
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
REPO = ROOT.parents[1]


def fragment(file, start, end):
    text = (REPO / file).read_text(encoding="utf-8")
    if text.count(start) != 1 or text.count(end) != 1:
        raise ValueError(f"ambiguous source: {file}, {start} .. {end}")
    return text[text.index(start):text.index(end, text.index(start))]


def source():
    cache = fragment("peri-model/src/anthropic/cache.rs", "pub(super) fn apply_cache_to_messages",
                     "/// 兼容端点要求 thinking")
    page = fragment("peri-acp-types/src/history_page.rs", "pub struct HistorySegmentPlan {",
                    "    /// 阶段二：把本段的正文与首段的继承区")
    bridge = "peri-agent/src/agent/agent_model_bridge.rs"
    scan = fragment(bridge, "            if let BaseMessage::Ai { tool_calls, .. } = message {",
                    "\n        }\n\n        messages\n            .iter()\n            .enumerate()")
    lookup = fragment(bridge, "                    let name = tool_names.get(tool_call_id)",
                      "                    Ok(ModelMessage::ToolResult {")
    parts = [cache, page, scan, lookup]
    digest = sha256("\0".join(parts).encode()).hexdigest()
    if digest != "7b94b554de26e2c280a77fd6b90e796d83029ce47166206b87ea0b6ad401e0a4":
        raise ValueError(f"review changed Rust extracts: {digest}")
    return RUST.replace("CACHE", cache).replace("PLAN", page).replace("SCAN", scan).replace("LOOKUP", lookup)


# The ID-to-name pass receives valid tool calls only. Provider state, content
# conversion and validation of the original messages are outside this slice.
RUST = r"""
use std::io::{self, BufRead};
use std::collections::BTreeMap;
use serde_json::{json, Value};
mod cache {
    use super::*;
    CACHE
}
type MessageId = usize;
#[derive(Clone,Copy)]
struct HistoryPageCandidate { message_id: usize, encoded_bytes: usize }
PLAN
}
struct Call { id: String, name: String }
enum BaseMessage { Ai { tool_calls: Vec<Call> }, Other }
enum AgentError { LlmError(String) }
fn name(messages: &[BaseMessage], tool_call_id: &str) -> Result<usize,AgentError> {
    let mut tool_names = BTreeMap::new();
    for message in messages {
        SCAN
    }
    LOOKUP
    Ok(name.parse().unwrap())
}

fn main() {
    for line in io::stdin().lock().lines() {
        let v: Vec<usize> = line.unwrap().split_whitespace().map(|x| x.parse().unwrap()).collect();
        let ans = match v[1] {
            0 => {
                let (limit, budget) = (v[2], v[3]);
                let rows = v[4..].iter().take(limit+1).enumerate().map(|(i,&b)|
                    HistoryPageCandidate{ message_id:i+1, encoded_bytes:b }).collect();
                let p = HistorySegmentPlan::plan(rows,limit,budget);
                let ids = p.body_ids();
                assert!(ids.iter().copied().eq(1..=ids.len()));
                vec![ids.len(), p.has_more as usize]
            },
            1 => {
                let mut messages = vec![];
                for &bit in &v[2..] {
                    let block = if bit == 1 { json!({"type":"text","text":"中"}) }
                        else { json!({"type":"image"}) };
                    messages.push(json!({"role":"user","content":[block]}));
                    messages.push(json!({"role":"assistant","content":"ack"}));
                }
                cache::apply_cache_to_messages(&mut messages);
                messages.iter().step_by(2).enumerate().filter_map(|(i,msg)|
                    msg["content"][0].get("cache_control").map(|_| i)).collect()
            },
            2 => {
                let mut messages = vec![BaseMessage::Other];
                for c in &v[3..] {
                    let call = Call {id:(c/2).to_string(), name:(1+c%2).to_string()};
                    messages.push(BaseMessage::Ai {tool_calls:vec![call]});
                }
                let value = name(&messages,&v[2].to_string()).unwrap_or_else(|AgentError::LlmError(e)| {
                    assert_eq!(e, "tool result has no matching tool name"); 0
                });
                vec![value]
            },
            _ => unreachable!()
        };
        println!("[{},{}]", v[0], json!(ans));
    }
}
"""

LEAN = r"""
import H33.History
open H33.History H07.Prefix
def probe : List Nat → List Nat × List Nat
  | 0 :: l :: b :: sizes => (plan l b sizes, plan l b sizes)
  | 1 :: bits =>
    let xs := bits.map (· == 1)
    (targets xs, applied xs)
  | 2 :: key :: cs =>
    let calls := cs.map (fun c => (toString (c/2), toString (1+c%2)))
    let v := ((resolve calls (toString key)).getD "0").toNat!
    ([v],[v])
  | _ => panic! "bad case"
def main : IO Unit := do
  let stdin ← IO.getStdin
  repeat
    let s ← stdin.getLine
    if s.isEmpty then break
    let row := (s.trim.splitOn " ").map String.toNat!
    let (x, y) := probe row.tail
    IO.println s!"[{row.head!},{x},{y}]"
"""


def cases():
    for l, b, n in product(range(1, 5), (0, 1, 2, 3, 5, 524288), range(5)):
        for sizes in product((1, 2, 524289), repeat=n):
            yield 0, l, b, *sizes
    for n in range(10):
        for bits in product(range(2), repeat=n):
            yield 1, *bits
    for n in range(5):
        for calls in product(range(4), repeat=n):
            for key in range(3):
                yield 2, key, *calls


def read(cmd, data, n, width, cwd):
    result = subprocess.run(cmd, input=data, text=True, capture_output=True, cwd=cwd,
                            timeout=180, env={**os.environ, "CARGO_TARGET_DIR": str(cwd / "target")})
    if result.returncode:
        raise RuntimeError(result.stdout[-500:] + result.stderr[-1600:])
    rows = [json.loads(line) for line in result.stdout.splitlines()]
    if len(rows) != n or any(len(r) != width or r[0] != i for i, r in enumerate(rows)):
        raise ValueError("missing, extra or misordered rows")
    return rows


def main():
    rows = list(cases())
    data = "".join(" ".join(map(str, (i, *c))) + "\n" for i, c in enumerate(rows))
    raw = source()
    mutants = [("encoded_bytes > remaining", "encoded_bytes >= remaining"),
               ("index < target_index", "index > target_index"),
               ("tool_names.insert(call.id.clone(), call.name.clone())",
                "tool_names.entry(call.id.clone()).or_insert(call.name.clone())")]
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp)
        lean = path / "Test.lean"
        lean.write_text(LEAN)
        model = read(["lake","env","lean","-DwarningAsError=true","--run",str(lean)],
                     data, len(rows), 3, ROOT)
        (path / "src").mkdir()
        lock = path / "Cargo.lock"
        shutil.copyfile(REPO / "Cargo.lock", lock)
        pinned = tomllib.loads(lock.read_text())["package"]
        (version,) = [p["version"] for p in pinned if p["name"] == "serde_json"]
        (path / "Cargo.toml").write_text(
            '[package]\nname="h33-history"\nversion="0.1.0"\nedition="2021"\n[dependencies]\n'
            f'serde_json={{version="={version}",features=["preserve_order"]}}\n')
        def run(src):
            (path / "src/main.rs").write_text(src)
            result = read(["cargo","run","--quiet"], data, len(rows), 2, path)
            known = {(p["name"], p["version"], p.get("checksum")) for p in pinned}
            for pkg in tomllib.loads(lock.read_text())["package"]:
                if pkg["name"] != "h33-history" and (pkg["name"],pkg["version"],pkg["checksum"]) not in known:
                    raise ValueError(f"unexpected dependency {pkg['name']}")
            return [v for _,v in result]
        rust = run(raw)
        for i, old, refined in model:
            if rust[i] != refined:
                raise ValueError(f"{rows[i]}: expected {refined}, got {rust[i]}")
            equal = rows[i][0] != 1 or all(rows[i][j+1] for j in old)
            if (rust[i] == old) != equal:
                raise ValueError(f"unexpected comparison at {rows[i]}")
        for kind, (before,after) in enumerate(mutants):
            if raw.count(before) != 1:
                raise ValueError(f"mutation boundary {before}")
            changed = run(raw.replace(before, after))
            hit = [i for i in range(len(rows)) if rust[i] != changed[i]]
            if not hit or any(rows[i][0] != kind for i in hit):
                raise ValueError(f"invalid control {kind}")
            sample = [i for i,c in enumerate(rows) if c[0] == kind]
            diff = [i for i in sample if model[i][1] != rust[i]]
            print(("pages","markers","tool IDs")[kind], f"N={len(sample)} old differences={len(diff)} "
                  f"refined differences=0 mutant hits={len(hit)}")
            if kind == 1:
                print("all targets eligible:",len(sample)-len(diff),
                      "all users eligible:",sum(all(rows[i][1:]) for i in sample))
                i = rows.index((1,1,1,0,1))
                print("witness",rows[i][1:],model[i][1],rust[i])


if __name__ == "__main__":
    main()
