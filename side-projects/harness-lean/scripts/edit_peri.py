"""Rust Edit vs H32.Peri, run after lake build H32.Model with Python 3.10+ and rustc.

Only temporary UTF-8 files in one process. See H32/Experiments.md for the test boundary.
"""

import itertools
import json
from pathlib import Path
import subprocess
import tempfile

from intake import ROOT, extract


def source():
    fs = ROOT.parents[1] / "mcp-packages/workspace/src/filesystem"
    edit = (fs / "edit/edit_file_tool.rs").read_text(encoding="utf-8")
    tx = (fs / "transaction.rs").read_text(encoding="utf-8")
    sentinel = (ROOT.parents[1] / "peri-acp-types/src/sentinel.rs").read_text(encoding="utf-8")
    return (HARNESS.replace("SENTINEL_CODE", extract(
        sentinel, "//! Shared V1 grammar", "#[cfg(test)]",
        "757d0c07c02c338331d3ca387a35a6d4c53542af7a673c7629afe539183a5edc"))
        .replace("CONSTANT", extract(tx, "pub(crate) const SENTINEL_REJECTION", "type Registry =",
                 "e3fbb65fc59c034492f18d84478b512f2c93b4e56e02c82da7c9c45a05568c37"))
        .replace("LOCK_GUARD", extract(tx, "pub(crate) struct LockedTarget", "        let image = CommittedImage",
                 "26057ff9ea58e36c0cb0686bf04bf2bdd05e5272fbe98d93d0aab4ba0ff0f2d0"))
        .replace("REPLACE_CODE", extract(tx, "    pub(crate) fn replace(&self", "#[cfg(test)]\nstatic COMMIT_GATES",
                 "781507ace5b2e1f38fed16c085d7a8c7e54b3c53f419f1b21b741cf43217d7dc"))
        .replace("ERROR_TYPE", extract(tx, "pub(crate) enum CommitError", "/// Failure from a conditional",
                 "83ce58584828b8e6bff75aa2bd9f392257d73107f0257ff647abce473a91d1fa"))
        .replace("HINT_CODE", extract(edit, "pub(super) fn build_not_found_hint", "#[async_trait::async_trait]",
                 "d23517fc3543dc6dc0ee55421d22f7f71bf38c7cecaefb6ab79ef640587562c2"))
        .replace("EMPTY_CHECK", extract(edit, "        if old_string.is_empty() {", "        let resolved =",
                 "725de4333925d326f36685f93e91e6b2eba4c8bd9176e0624b2806030fc5dc07"))
        .replace("EDIT_CODE", extract(edit, "        transaction::with_target_lock(&resolved", None,
                 "ef24b94f34408b0188b1cc7ae4a44027c08426a9d4443edf784289da0476ee26")))


# The wrappers count logical file bytes at the actual read and write calls.
# Fixture setup, observation and readback are deliberately outside these counters.
HARNESS = r"""
use std::path::{Path, PathBuf};
use std::sync::{Mutex, atomic::{AtomicUsize, Ordering::Relaxed}};
static PRE: AtomicUsize = AtomicUsize::new(0);
static POST: AtomicUsize = AtomicUsize::new(0);
mod sentinel {
SENTINEL_CODE
}
mod transaction {
    use crate::{sentinel, Mutex, Path};
    use ::std::collections::HashMap;
    mod std {
        pub use ::std::{io, str};
        pub mod fs {
            use crate::{PRE, POST, Relaxed};
            pub use ::std::fs::{create_dir_all, metadata, remove_file, rename, set_permissions};
            pub fn read(p: &crate::Path) -> ::std::io::Result<Vec<u8>> {
                let bytes = ::std::fs::read(p)?;
                PRE.fetch_add(bytes.len(), Relaxed);
                Ok(bytes)
            }
            pub fn write(p: &crate::Path, bytes: &[u8]) -> ::std::io::Result<()> {
                ::std::fs::write(p, bytes)?;
                POST.fetch_add(bytes.len(), Relaxed);
                Ok(())
            }
        }
    }
    fn target_lock(_: &Path) -> &'static Mutex<()> {
        static LOCK: Mutex<()> = Mutex::new(());
        &LOCK
    }
    mod uuid {
        pub struct Uuid;
        impl Uuid { pub fn now_v7() -> usize { 1 } }
    }
    CONSTANT
    LOCK_GUARD
        Ok(())
    }
    REPLACE_CODE
    ERROR_TYPE
}
mod path_hints {
    pub fn with_path_hint(s: &str, _: &str, _: &crate::Path) -> String { s.to_owned() }
}
mod filesystem { pub mod edit {
    use crate::{transaction::{self, CommitError, SENTINEL_REJECTION}, PathBuf};
    struct ToolFailure;
    impl ToolFailure {
        fn new(s: impl ToString, _: impl ToString) -> String { s.to_string() }
    }
    HINT_CODE
    pub struct Probe { pub cwd: String }
    impl Probe {
        pub fn apply(&self, resolved: PathBuf, old_string: &str, new_string: &str,
                     replace_all: bool) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
            EMPTY_CHECK
            EDIT_CODE
}}
fn decode(s: &str) -> String {
    let b: Vec<_> = (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i+2], 16).unwrap()).collect();
    String::from_utf8(b).unwrap()
}
fn main() {
    let path = std::env::current_dir().unwrap().join("input");
    let tool = filesystem::edit::Probe { cwd: ".".to_string() };
    for (i, line) in std::io::stdin().lines().enumerate() {
        let line = line.unwrap();
        let mut args = line.split('\t');
        std::fs::write(&path, decode(args.next().unwrap())).unwrap();
        let (mut seen, mut writes) = (0, 0);
        let mut out = vec![];
        for op in args {
            let status = if op == "R" {
                seen += std::fs::read(&path).unwrap().len();
                4
            } else {
                let a: Vec<_> = op.split(':').collect();
                match tool.apply(path.clone(), &decode(a[0]), &decode(a[1]), a[2] == "1") {
                    Ok(_) => { writes += 1; 3 }
                    Err(e) if e.to_string().starts_with("old_string cannot be empty") => 0,
                    Err(e) if e.to_string().starts_with("old_string not found") => 1,
                    Err(e) if e.to_string().starts_with("old_string is not unique") => 2,
                    Err(e) if e.to_string() == transaction::SENTINEL_REJECTION => 5,
                    Err(e) => panic!("{e}"),
                }
            };
            let mut row = vec![status];
            row.extend(std::fs::read(&path).unwrap().into_iter().map(usize::from));
            out.push(row);
        }
        out.insert(0, vec![i, PRE.swap(0, Relaxed), POST.swap(0, Relaxed), seen, writes]);
        println!("{out:?}");
    }
}
"""

LEAN = """
import H32.Model
open H32.Peri
def code : Result → Nat
  | .empty => 0
  | .missing => 1
  | .many => 2
  | .commit => 3
def observe (xs : Bytes) : List Op → List Bytes
  | [] => []
  | .read :: ops => (4 :: xs) :: observe xs ops
  | .write old new all :: ops =>
    let (status, ys) := edit xs old new all
    (code status :: ys) :: observe ys ops
def check (i : Nat) (xs : Bytes) (ops : List Op) : IO Unit := do
  let r := run xs ops
  IO.println ([i, r.pre, r.post, r.seen, r.commits] :: observe xs ops)
#eval do
  let mut i := 0
  for xs in DOCS do
    for old in NEEDLES do
      for new in REPLACEMENTS do
        for all in [false, true] do
          check i xs [.write old new all]
          i := i+1
"""


def bits(max_size):
    return ["".join(x) for n in range(max_size+1) for x in itertools.product("ab", repeat=n)]


def probes():
    docs, olds, news = bits(4), bits(2), ["", "x", "xy"]

    def as_lists(words):
        return str([list(x.encode()) for x in words])

    lean = (LEAN.replace("DOCS", as_lists(docs)).replace("NEEDLES", as_lists(olds))
            .replace("REPLACEMENTS", as_lists(news)))
    cases = [(xs, [(old, new, mode)]) for xs, old, new, mode in
             itertools.product(docs, olds, news, [0, 1])]
    extra = [
        ("ab", [("a", "b", 0), ("b", "x", 0)]),
        ("ab", [("a", "b", 0), None, ("bb", "bx", 0)]),
        ("ab", [("ab", "ba", 0), ("a", "x", 0)]),
        ("aaa", [("aa", "b", 0)]),
        ("甲\r\n乙\r\n", [("甲", "新甲", 0), None, ("乙", "", 0)]),
        ("αα", [("α", "αα", 1), ("αα", "x", 1)]),
        ("a\nb", [("a", "x\ny", 0), ("a\nb", "z", 0), None, ("y\nb", "z", 0)]),
    ]
    for n in (1, 2, 8, 32):
        one = ("ba", "bb", 0)
        extra.extend([("b" + "a"*n, [one]*n),
                      ("b" + "a"*n, [one, None]*(n-1) + [one]),
                      ("b" + "a"*n, [("a", "b", 1)])])
    for xs, ops in extra:
        def op(x):
            if x is None:
                return "Op.read"
            a, b, mode = x
            return f"Op.write {list(a.encode())} {list(b.encode())} {str(bool(mode)).lower()}"
        lean += f"  check {len(cases)} {list(xs.encode())} [{', '.join(map(op, ops))}]\n"
        cases.append((xs, ops))
    return cases, lean


def encoded(cases):
    def fmt(op):
        return "R" if op is None else f"{op[0].encode().hex()}:{op[1].encode().hex()}:{op[2]}"
    return "".join("\t".join([xs.encode().hex(), *map(fmt, ops)]) + "\n" for xs, ops in cases)


def records(cmd, stdin, directory, count):
    result = subprocess.run(cmd, input=stdin, text=True, cwd=directory, stdout=subprocess.PIPE, timeout=120)
    if result.returncode:
        raise RuntimeError(f"{cmd} failed with status {result.returncode}. {result.stdout[-1500:]}")
    output = result.stdout
    records = [json.loads(row) for row in output.splitlines()]
    if [r[0][0] for r in records] != list(range(count)):
        raise ValueError("missing, extra or out-of-order probes")
    return records


def run_rust(tmp, src, cases):
    binary = tmp / "driver"
    subprocess.run(["rustc", "--edition=2021", "-Dwarnings", "-Adead_code",
                    "-C", "strip=symbols", "-o", binary, "-"], input=src, text=True,
                   timeout=120, cwd=tmp, check=True)
    return records([binary], encoded(cases), tmp, len(cases))


def main():
    cases, program = probes()
    expected = records(["lake", "env", "lean", "-DwarningAsError=true", "--stdin"],
                       program, ROOT, len(cases))
    with tempfile.TemporaryDirectory() as directory:
        tmp = Path(directory)
        src = source()
        sentinel = "... [TOKEN 字符已省略] ..."
        rows = run_rust(tmp, src, cases + [(sentinel, [("TOKEN", "12", 0)])])
        if rows.pop() != [[len(cases), len(sentinel.encode()), 0, 0, 0], [5, *sentinel.encode()]]:
            raise ValueError("projection guard did not preserve the input")
        for i, (got, want) in enumerate(zip(rows, expected, strict=True)):
            if len(got) != len(cases[i][1])+1 or got != want:
                raise ValueError((cases[i], got, want))
        gate = "if occurrences > 1 {"
        if src.count(gate) != 1:
            raise ValueError("unexpected uniqueness gate")
        mutant = run_rust(tmp, src.replace(gate, "if occurrences > 2 {"), cases)
        failures = [i for i, (a, b) in enumerate(zip(mutant, rows, strict=True)) if a != b]
        # Reconstruct the pre-image for each real step, including steps
        # that run on the output of earlier successful writes.
        changed = []
        for i, (xs, ops) in enumerate(cases):
            before = xs.encode()
            for op, step in zip(ops, rows[i][1:], strict=True):
                if op and not op[2] and op[0] and before.count(op[0].encode()) == 2:
                    changed.append(i)
                    break
                before = bytes(step[1:])
        if not failures or failures != changed:
            raise ValueError(("unexpected mutant behavior", failures, changed))
        print(f"Rust and Lean agree for {len(cases)} cases, {sum(len(o) for _, o in cases)} steps.")
        print(f"Protected projection rejected. Mutant differs in {len(failures)} cases.")
        for n, start in zip((1, 2, 8, 32), range(len(rows)-12, len(rows), 3), strict=True):
            print("n =", n, "pre + post + seen =", [sum(r[0][1:4]) for r in rows[start:start+3]])


if __name__ == "__main__":
    main()
