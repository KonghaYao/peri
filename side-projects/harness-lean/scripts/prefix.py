"""Check Anthropic's target selection against H07.Prefix on nonempty user lists.

Run after lake build H07.Prefix. Needs Python 3.10+ and rustc. Only the target
selection slice is compiled. JSON grouping, fallback and tokenization are
outside the comparison. All generated files live in a temporary directory.
"""

from hashlib import sha256
import json
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT.parents[1] / "peri-model/src/anthropic/cache.rs"
START = "    let mut target_indices ="
END = "    target_indices.sort_unstable();"
DIGEST = "3d77e04de1cc76c36253aa85cca1f2638d6396c127a139baa6d8b7aec6bfc9a0"
LIMIT = 128


def selection():
    source = SOURCE.read_text(encoding="utf-8")
    if source.count(START) != 1 or source.count(END) != 1:
        raise ValueError("target selection must have unique boundaries")
    start = source.index(START)
    part = source[start:source.index(END, start) + len(END)]
    if sha256(part.encode()).hexdigest() != DIGEST:
        raise ValueError("review changed target selection before running")
    return part


def output(args, source):
    completed = subprocess.run(
        args, input=source, text=True, capture_output=True, cwd=ROOT, timeout=120,
    )
    if completed.returncode:
        raise RuntimeError(f"{args[0]} failed\n{completed.stdout}\n{completed.stderr}")
    return completed.stdout.splitlines()


def lean():
    probe = f"""import H07.Prefix
open H07.Prefix
#eval do
  for n in [1:{LIMIT + 1}] do
    IO.println ((List.range n).filter (mark n))
"""
    return [json.loads(line) for line in output(
        ["lake", "env", "lean", "-DwarningAsError=true", "--stdin"], probe,
    )]


def rust(part):
    # Non-user messages between these positions make ordinal/index mixups visible.
    probe = """
fn main() {
    for n in 1..=LIMIT {
        let user_indices: Vec<usize> = (0..n).map(|i| 1 + i * 3).collect();
        SELECTION
        println!("{:?}", target_indices);
    }
}
""".replace("LIMIT", str(LIMIT)).replace("SELECTION", part)
    with tempfile.TemporaryDirectory() as directory:
        binary = Path(directory) / "prefix_probe"
        output(["rustc", "--edition=2021", "-Dwarnings", "-o", str(binary), "-"], probe)
        return [json.loads(line) for line in output([str(binary)], "")]


def mismatches(expected, actual):
    if len(expected) != LIMIT or len(actual) != LIMIT:
        raise ValueError("incomplete probe output")
    return [n for n, (xs, ys) in enumerate(zip(expected, actual, strict=True), 1)
            if [1 + i * 3 for i in xs] != ys]


if __name__ == "__main__":
    piece = selection()
    model = lean()
    differences = mismatches(model, rust(piece))
    if differences:
        raise RuntimeError(f"wrong target positions at lengths {differences}")
    # Drop the penultimate target by selecting the last one twice.
    mutated = piece.replace("len() - 2", "len() - 1")
    if mismatches(model, rust(mutated)) != list(range(3, LIMIT + 1)):
        raise RuntimeError("unexpected control result")
    print(f"Rust target positions matched Lean for lengths 1..{LIMIT}. "
          f"Negative control diverged exactly for 3..{LIMIT}.")
