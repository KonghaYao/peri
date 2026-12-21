"""Replay single-file apply_patch probes in a fresh temporary directory. Python 3.10+."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import shutil
import subprocess
import tempfile


def read_then_anchor(contents):
    # The second-to-last line is the intended heading in both readback fixtures.
    return "@@\n " + contents.splitlines()[-2] + "\n-old\n+new"


def read_last_without_anchor(contents):
    return "@@\n-" + contents.splitlines()[-1] + "\n+new"


def read_first(contents):
    return "@@\n-" + contents.splitlines()[0] + "\n+final"


# Each step declares the exact post-image. None requires a lookup rejection
# and an unchanged file. Only a callable uses a read by the editing policy.
SOURCE = "alpha\nmiddle\nbeta\n"
GROW = "@@\n-alpha\n+A\n+extra"
LAST = "@@\n-beta\n+B"
FIRST = "@@\n-alpha\n+stage"
FINAL = "@@\n-stage\n+final"
PAIR = "left\nx\nright\nold\n"
BOTH = "left\nold\nright\nold\n"
RIGHT = "left\nold\nright\nnew\n"
WRONG = "left\nnew\nright\nold\n"
CREATE = "@@\n-x\n+old"
CHANGE = "@@\n-old\n+new"


def cases(legacy):
    yield "grow", SOURCE, [(GROW + "\n" + LAST, "A\nextra\nmiddle\nB\n")]
    yield "reverse", SOURCE, [(LAST + "\n" + GROW, None)]
    yield "dependent", SOURCE, [(FIRST + "\n" + FINAL, None)]
    yield "alias", "alpha\nstage\n", [(FIRST + "\n" + FINAL, "stage\nfinal\n")]
    yield "chain-read", SOURCE, [(FIRST, "stage\nmiddle\nbeta\n"), (read_first, "final\nmiddle\nbeta\n")]
    yield "chain", SOURCE, [(FIRST, "stage\nmiddle\nbeta\n"), (FINAL, "final\nmiddle\nbeta\n")]
    yield "stale", "tag\nold\n", [("@@\n-tag\n+next", "next\nold\n"), ("@@\n tag\n-old\n+new", None)]
    yield "reread", "tag\nold\n", [("@@\n-tag\n+next", "next\nold\n"), (read_then_anchor, "next\nnew\n")]
    yield "duplicate", BOTH, [(CHANGE, WRONG)]
    yield "heading", BOTH, [("@@ right\n-old\n+new", RIGHT)]
    yield "batch", PAIR, [(CREATE + "\n" + CHANGE, RIGHT)]
    yield "serial", PAIR, [(CREATE, BOTH), (CHANGE, WRONG)]
    yield "serial-right", PAIR, [(CREATE, BOTH), ("@@\n right\n-old\n+new", RIGHT)]
    yield "read-bare", PAIR, [(CREATE, BOTH), (read_last_without_anchor, WRONG)]
    yield "read-right", PAIR, [(CREATE, BOTH), (read_then_anchor, RIGHT)]
    yield "exact-first", "    old\nold\n", [(CHANGE, "    old\nnew\n")]
    yield "trim", "    old\n", [(CHANGE, "new\n")]
    yield "context", "    h\n    old\n", [
        ("@@\n h\n-    old\n+    new", ("h" if legacy else "    h") + "\n    new\n")
    ]


# Pinned upstream probe. Use the original search, replacement and
# serialization routines. The adapter parses only the grammar in cases().
DIGESTS = {
    "seek_sequence": "a6d0d35b628a4f1e6f8ba77c533046c27e585a8bdd94ee6cd21d2585b39e34e0",
    "text_file": "35cbbdeb91e86780d99fccd097a5dba2772f048730556b73d685e94658ddc6e3",
    "file_update": "9a2e4f4ccef98e34709bec522554729bfdfd188bb92b7db87ddc7bab87f866e6",
}
ADAPTER = r'''
use text_file::{Replacement, SourceFile};
enum ApplyPatchError { ComputeReplacements(String) }
#[derive(Default)]
struct UpdateFileChunk {
    change_context: Option<String>, old_lines: Vec<String>, new_lines: Vec<String>,
    is_end_of_file: bool, context_line_indices: Vec<(usize, usize)>
}
fn main() {
    let input = std::io::read_to_string(std::io::stdin()).unwrap();
    let mut chunks: Vec<UpdateFileChunk> = vec![];
    for l in input.lines().skip(2).take_while(|s| *s != "*** End Patch") {
        if l == "@@" || l.starts_with("@@ ") {
            chunks.push(UpdateFileChunk {
                change_context: l.strip_prefix("@@ ").map(String::from), ..Default::default()
            });
            continue;
        }
        let c = chunks.last_mut().unwrap();
        let (prefix, text) = l.split_at(1);
        assert!(matches!(prefix, " " | "-" | "+"));
        if prefix == " " { c.context_line_indices.push((c.old_lines.len(), c.new_lines.len())); }
        if prefix != "+" { c.old_lines.push(text.into()); }
        if prefix != "-" { c.new_lines.push(text.into()); }
    }
    let path = "sample.txt";
    let mut f = SourceFile::parse(&std::fs::read_to_string(path).unwrap());
    match compute_replacements(&f.line_texts(), path, &chunks) {
        Ok(rs) => { f.apply_replacements(&rs); std::fs::write(path, f.into_contents()).unwrap() }
        Err(ApplyPatchError::ComputeReplacements(e)) => { eprintln!("{e}"); std::process::exit(1) }
    }
}
'''


def upstream(directory, tmp):
    def source(name):
        data = (directory / f"{name}.rs").read_bytes()
        if sha256(data).hexdigest() != DIGESTS[name]:
            raise ValueError(f"check source version and line endings in {name}.rs")
        return data.decode()

    program = "".join(f"mod {name} {{\n{source(name)}\n}}\n" for name in ["seek_sequence", "text_file"])
    update = source("file_update")
    program += update[update.index("fn compute_replacements("):update.index("/// Intended result")]
    binary = tmp / "replay"
    subprocess.run(["rustc", "--edition=2024", "-Dwarnings", "-", "-o", binary],
                   input=program + ADAPTER, text=True, check=True, timeout=120)
    return binary


def request(name, body):
    return f"*** Begin Patch\n*** Update File: {name}\n{body}\n*** End Patch\n"


def apply(binary, path, body):
    patch = request(path if binary is None else path.name, body)
    if binary is None:
        print(json.dumps({"patch": patch}), flush=True)
        outcome = input()  # Operator reports actual result, never an expected status.
        if outcome not in ("ok", "missing"):
            raise ValueError(outcome)
        return outcome == "ok"
    result = subprocess.run([binary], input=patch, cwd=path.parent,
                            text=True, capture_output=True, timeout=20)
    if result.returncode != 0:
        if result.returncode != 1 or "Failed to find expected lines" not in result.stderr + result.stdout:
            raise RuntimeError(result)
        return False
    return True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--interactive", action="store_true", help="emit a JSON patch, read ok or missing")
    mode.add_argument("--upstream", type=Path, help="pinned codex-rs/apply-patch/src directory")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as folder:
        tmp = Path(folder).resolve()
        legacy = False
        if args.interactive:
            binary = None
        elif args.upstream:
            binary = upstream(args.upstream, tmp)
        else:
            command = shutil.which("apply_patch")
            if not command:
                parser.error("install apply_patch or choose --interactive / --upstream")
            binary = Path(command).absolute()
            # Only this observed build rewrote the indentation of a pure context line.
            digest = sha256(binary.read_bytes()).hexdigest()
            legacy = digest == "0752792c231e6e0ccb454b068e99832c97faec4bbce029c6f67b933b116c7043"
            print(f"CLI sha256={digest}, expect rewritten context={legacy}")
        path = tmp / "sample.txt"
        count = writes = rejected = reads = read_bytes = 0
        for name, initial, steps in cases(legacy):
            count += 1
            path.write_bytes(initial.encode())
            before = initial
            sent, previous = 0, read_bytes
            for i, (body, expected) in enumerate(steps, 1):
                if callable(body):
                    text = path.read_bytes()
                    reads += 1
                    read_bytes += len(text)
                    body = body(text.decode())
                sent += len(request(path.name, body).encode())
                ok = apply(binary, path, body)
                actual = path.read_bytes()
                after = before if expected is None else expected
                if ok != (expected is not None) or actual != after.encode():
                    raise ValueError(f"{name} step {i} returned {ok}, got {actual!r}, expected {after!r}")
                before = after
                writes += int(ok)
                rejected += int(not ok)
            if not args.interactive:
                print(f"{name} patches={len(steps)} request_bytes={sent} read_bytes={read_bytes - previous}")
        print(f"{count} traces, {writes} successful patches, {rejected} lookup rejections, "
              f"{reads} policy reads ({read_bytes} bytes). All statuses and post-images matched.")


if __name__ == "__main__":
    main()
