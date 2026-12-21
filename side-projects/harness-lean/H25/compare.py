"""Compare H07 with unedited Peri source excerpts compiled in an isolated fixture."""

from collections import Counter
from hashlib import sha256
from itertools import product
from pathlib import Path
from subprocess import PIPE, run
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
AGENT = ROOT.parents[1] / "peri-agent/src"

# Mutate only the temporary copy. An expected disagreement must be an actual
# observation, never a compiler failure, panic or output truncation.
MUTATIONS = (
    ("empty", "id.is_empty()", "id.trim().is_empty()"),
    ("duplicate", "(count > 1)", "(count > 2)"),
    ("stale", "if record.attempt_id.as_deref() !=", "if false && record.attempt_id.as_deref() !="),
    ("phase", "if record.state != AsyncResultState::InFlight", "if false"),
    ("retired", "if !record.retires_on_cover", "if record.retires_on_cover"),
    ("request", "if record.attempt_id.as_deref() !=",
     "if record.request_id.as_deref() != Some(receipt.request_id.as_str()) || record.attempt_id.as_deref() !="),
    ("replay", "covered += 1;", "covered += receipt.included_ids.iter().filter(|x| *x == id).count();"),
)


def replace_once(text, old, new):
    if text.count(old) != 1:
        raise ValueError(f"Expected a single occurrence of {old!r}")
    return text.replace(old, new)


def extract(path, start, stop, label):
    text = path.read_text(encoding="utf-8")
    if text.count(start) != 1 or text.count(stop) != 1:
        raise ValueError(f"{label}: ambiguous or missing source anchor in {path}")
    i = text.index(start)
    j = text.index(stop, i)
    block = text[i:j].rstrip("\n")
    first = 1 + text.count("\n", 0, i)
    last = first + block.count("\n")
    print(f"{label} {path.name}:{first}-{last} sha256={sha256(block.encode()).hexdigest()}")
    return block


def fixture():
    dispatcher = AGENT / "agent/stages/tool_dispatch/tool_dispatcher.rs"
    mailbox = AGENT / "session/async_result_mailbox.rs"
    parts = {
        "DISPATCH": extract(dispatcher, "    let invalid_ids:", "        let resolved = ctx\n", "ID"),
        "PHASE": extract(mailbox, "#[derive(Debug, Clone, Copy, PartialEq, Eq)]\npub enum AsyncResultState",
                         "impl AsyncResultState {", "phase"),
        "RECEIPT": extract(mailbox, "pub struct RequestReceipt {", "impl RequestReceipt {", "receipt"),
        "COVER": extract(mailbox, "    pub fn cover_after_commit(", "    /// 标记本次 attempt", "cover"),
    }
    text = (HERE / "probe.rs.in").read_text(encoding="utf-8")
    for name, code in parts.items():
        text = replace_once(text, f"@@{name}@@", code)
    return text


def samples():
    for size in range(6):
        for ids in product(["", "a", "A", " ", "读"], repeat=size):
            yield "\t".join(("D", *ids))
    for size in range(4):
        for ids in product("012", repeat=size):
            for phases in product("mcrfptxbsz", repeat=2):
                yield f"M\t{''.join(phases)}\t{''.join(ids)}"


def cohort(row):
    if row.startswith("D"):
        return "dispatch"
    return "synthetic" if "z" in row.split("\t")[1] else "receipt"


def observe(argv, cases):
    payload = ("\n".join(cases) + "\n").encode()
    result = run(argv, cwd=ROOT, input=payload, stdout=PIPE, check=True, timeout=120)
    lines = result.stdout.decode().splitlines()
    if len(lines) != len(cases):
        raise ValueError(f"{argv[0]} returned {len(lines)} rows for {len(cases)} inputs")
    for row, line in zip(cases, lines):
        if not line.startswith(row[0]):
            raise ValueError(f"Unexpected observation for {row!r}: {line!r}")
    return lines


# Independent positive/negative anchors guard against both codecs drifting
# together. These are selected outcomes, not a third algorithm.
def check_examples(cases, oracle):
    expected = {
        "D": "D",
        "D\t": "D0",
        "D\tA\ta\tA\t ": "D0101",
        "M\tft\t011": "M2cm0cm",
        "M\tfx\t01": "M!fx!fx",
        "M\tpm\t0": "M1cm0cm",
        "M\tfm\t2": "M0fm0fm",
        "M\tfz\t01": "M!fr!fr",
        "M\tfz\t0": "M1cr0cr",
    }
    results = dict(zip(cases, oracle))
    groups = Counter(map(cohort, results))
    if groups != dict(dispatch=3906, receipt=3240, synthetic=760) or len(results) != len(cases):
        raise ValueError(f"Unexpected H25 input distribution or duplicate rows: {groups}")
    for row, answer in expected.items():
        if results.get(row) != answer:
            raise ValueError(f"Unexpected anchor for {row!r}: {results.get(row)!r}, expected {answer}")


def main():
    cases = list(samples())
    source = fixture()
    run(["lake", "build", "H07.Dispatch", "H07.Mailbox"], cwd=ROOT, check=True)
    oracle = observe(["lake", "env", "lean", "--run", "H25/Probe.lean"], cases)
    check_examples(cases, oracle)
    with TemporaryDirectory(prefix="peri-h25-") as d:
        src = Path(d) / "probe.rs"
        exe = Path(d) / "probe"

        def diffs(code):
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
                raise ValueError(f"Missed mutation {name}")
            hits = Counter(cohort(row) for row, _, _ in errors)
            if name == "phase" and not hits["synthetic"]:
                raise ValueError("Ready with a matching attempt did not exercise the phase guard")
            print(f"Detected {name} {dict(hits)}, first (input, Lean, Rust): {errors[0]!r}")

    print(f"H25: {len(cases)} rows {dict(Counter(map(cohort, cases)))}, "
          f"0 differences, {len(MUTATIONS)} mutations detected")


if __name__ == "__main__":
    main()
