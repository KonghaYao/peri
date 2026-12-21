"""Controlled encodings, not vendor runtimes. Run after lake build H32."""
import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
MODES = ("literal", "range", "row", "snapshot", "patch", "lsp", "whole")
PATH = "/p"


def check(test, what):
    if not test:
        raise ValueError(what)


def js(**data):
    return json.dumps(data, ensure_ascii=False, separators=(",", ":"))


def size(x):
    return len(x.encode("utf-8"))


def body(doc):
    return "".join(line + "\n" for line in doc)


def header(rev):
    # Width only. Successful validation is modeled by full image equality.
    return f"[{PATH}#{rev:04X}]\n"


def line_key(i, line):
    # Synthetic two-character labels in these small controlled fixtures.
    return f"{i+1}#{line[0]}{line[-1]}"


def view(mode, doc, rev):
    if mode == "row":
        return "".join(f"{line_key(i, x)}|{x}\n" for i, x in enumerate(doc))
    return (header(rev) if mode == "snapshot" else "") + "".join(
        f"{i+1}:{x}\n" for i, x in enumerate(doc))


@dataclass
class Log:
    mode: str
    reads: int = 0
    writes: int = 0
    read_bytes: int = 0
    write_bytes: int = 0
    receipt: int = 0

    def read(self, doc):
        self.known = doc.copy()
        self.tag = header(self.writes)
        self.keys = [line_key(i, x) for i, x in enumerate(doc)]
        self.reads += 1
        self.read_bytes += size(js(file_path=PATH)) + size(view(self.mode, doc, self.writes))

    def write(self, arg, response=""):
        self.writes += 1
        self.write_bytes += size(arg)
        self.receipt += size(response)

    def result(self):
        total = self.read_bytes + self.write_bytes + self.receipt
        return [self.reads, self.writes, self.read_bytes, self.write_bytes, self.receipt, total]


def apply_group(log, doc, edits, target, end):
    """Independent changes. 'edits' holds increasing unique zero-based ranks."""
    mode = log.mode
    before = body(log.known)
    image = doc.copy()
    changes = [(i, log.known[i], target[i]) for i in edits]
    if mode == "all":
        rules = [("A", "B")]
        if end == len(log.known[0]):
            rules.append(("x", "y"))
        for old, new in rules:
            log.write(js(file_path=PATH, old_string=old, new_string=new, replace_all=True))
            image = body(image).replace(old, new).splitlines()
    elif mode in ("literal", "range"):
        groups = [[i] for i in edits] if mode == "literal" else [edits]
        for g in groups:
            # A contiguous old/new string may cover unchanged intervening lines.
            left, right = g[0], g[-1]
            old = "\n".join(log.known[left:right] + [log.known[right][:end]])
            new = "\n".join(target[left:right] + [target[right][:end]])
            check(body(image).count(old) == 1, "ambiguous literal")
            log.write(js(file_path=PATH, old_string=old, new_string=new))
            image = body(image).replace(old, new, 1).splitlines()
    elif mode == "whole":
        arg = js(file_path=PATH, content=body(target))
        log.write(arg)
        image = json.loads(arg)["content"].splitlines()
    elif mode == "patch":
        arg = f"*** Begin Patch\n*** Update File: {PATH}\n"
        cursor = 0
        for _, old, new in changes:
            arg += f"@@\n-{old}\n+{new}\n"
            i = doc.index(old, cursor)
            cursor = i + 1
            image[i] = new
        log.write(arg + "*** End Patch\n")
    elif mode == "snapshot":
        arg = log.tag
        for i, _, new in changes:
            arg += f"PUT {i+1}.={i+1}:\n+{new}\n"
        check(log.tag == header(log.writes) and body(doc) == before, "changed snapshot")
        for i, _, new in reversed(changes):
            image[i] = new
        log.tag = header(log.writes+1)
        log.write(arg, log.tag)
    elif mode == "row":
        ops = [dict(op="replace", pos=log.keys[i], lines=[new]) for i, old, new in changes]
        arg = js(path=PATH, edits=ops)
        for op in reversed(json.loads(arg)["edits"]):
            i = int(op["pos"].split("#")[0])-1
            check(op["pos"] == line_key(i, image[i]), "changed row")
            image[i] = op["lines"][0]
        for i in edits:
            log.keys[i] = line_key(i, image[i])
        log.write(arg, "".join(log.keys[i] + "\n" for i in edits))
    elif mode == "lsp":
        ops = [dict(range=dict(start=dict(line=i, character=0), end=dict(line=i, character=end)),
                    newText=new[:end]) for i, _, new in changes]
        arg = js(textDocument=dict(uri="file:///p", version=log.writes), edits=ops)
        for op in reversed(json.loads(arg)["edits"]):
            i = op["range"]["start"]["line"]
            image[i] = op["newText"] + image[i][op["range"]["end"]["character"]:]
        log.write(arg)
    else:
        raise ValueError(mode)
    check(image == target, (mode, "wrong image"))
    # Deterministic local replay, using only the requests after success.
    for i, _, new in changes:
        log.known[i] = new
    return image


def initial(width):
    return [f"A{i:04d}" + "x"*(width-5) for i in range(128)]


def run(mode, width, count, scenario, span=None):
    """All policies see the same initial numbered view and the same target."""
    log = Log(mode)
    doc = initial(width)
    log.read(doc)
    if scenario in ("tiny", "bulk"):
        indices = [i*128//count for i in range(count)]
        target = log.known.copy()
        end = span if span is not None else (5 if scenario == "tiny" else width)
        for i in indices:
            target[i] = "B" + log.known[i][1:5] + "y"*(end-5) + log.known[i][end:]
        apply_group(log, doc, indices, target, end)
    else:
        # Separate observed post-images, so composing to the final write is illegal.
        for k in range(count):
            if k and scenario == "reread":
                log.read(doc)
            target = log.known.copy()
            target[95] = chr(66+k) + "0095" + ("y" if k % 2 == 0 else "x")*(width-5)
            doc = apply_group(log, doc, [95], target, width)
    return log.result()


def locator_probes():
    """Cross-check the Lean one-row model on every binary four-row file."""
    from itertools import product
    for doc in product(range(2), repeat=4):
        for ctx in ([], [0], [1]):
            for old in (0, 1):
                q = list(doc)
                hits = [i for i, x in enumerate(doc)
                        if i >= len(ctx) and x == old and q[i-len(ctx):i] == ctx]
                base = f"{q} {ctx}"
                yield (f"unique {base} {old}", hits[0] if len(hits) == 1 else -1)
                for start in (0, 1, 3):
                    after = [i for i in hits if i >= start+len(ctx)]
                    yield (f"first {base} {start} {old}", after[0] if after else -1)
        for i in range(4):
            yield (f"row id {list(doc)} {i} 1", i if doc[i] == 1 else -1)
            yield (f"snapshot {[0]*4} {list(doc)} {i}", i if not any(doc) else -1)


def validate(results):
    probes = list(locator_probes())
    lines = ["import H32.Locator", "import H32.Matrix", "open H32.Locator H32.Cost",
             "def asInt : Option Nat → Int | none => -1 | some n => Int.ofNat n"]
    expected = []
    for expr, value in probes:
        lines.append(f"#eval asInt ({expr})")
        expected.append(value)
    for _, _, _, _, (_, _, read, write, ack, total) in results:
        lines.append(f"#eval bill bytes [⟨0,{read}⟩,⟨{write},{ack}⟩]")
        expected.append(total)
    # An independent byte formula calibrated once. Sweep all 124 sizes.
    for m in range(5, 129):
        for mode, expr in [("literal", f"(H32.Matrix.literal {m})"),
                           ("snapshot", "H32.Matrix.snap"), ("patch", "H32.Matrix.patch")]:
            lines.append(f"#eval bill bytes {expr}")
            expected.append(run(mode, 128, 8, "bulk", span=m)[-1])
    for mode, scenario, expected_total in [("literal", "serial", 19382), ("row", "serial", 18926),
                                           ("literal", "reread", 137920), ("row", "reread", 140152)]:
        check(run(mode, 128, 8, scenario)[-1] == expected_total, "reread calibration")
    checked = subprocess.run(["lake", "env", "lean", "-DwarningAsError=true", "--stdin"],
                             cwd=ROOT, text=True, input="\n".join(lines)+"\n",
                             capture_output=True, timeout=180)
    check(checked.returncode == 0, (checked.stderr, checked.stdout[-400:]))
    got = list(map(int, checked.stdout.splitlines()))
    check(got == expected, "Lean/Python projection mismatch")
    print(f"Passed {len(probes)} locator probes and {len(results)} cost sums and 372 calibrated sizes.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--details", action="store_true", help="print each request/response breakdown")
    args = parser.parse_args()
    results = []
    cases = [(s, w, n) for s in ("bulk", "tiny") for w in (16, 128, 512)
             for n in (1, 4, 8, 32, 128)] + [("serial", 128, 8), ("reread", 128, 8)]
    print("scenario width count", *MODES)
    for s, w, n in cases:
        totals = []
        for mode in MODES:
            result = run(mode, w, n, s)
            results.append((s, w, n, mode, result))
            totals.append(result[-1])
        print(s, w, n, *totals)
    if args.details:
        print("scenario width count mode reads writes read_B write_B ack_B total_B")
        for s, w, n, mode, result in results:
            print(s, w, n, mode, *result)
    for scenario in ("tiny", "bulk"):
        for width in (16, 128, 512):
            print("replace_all", scenario, width, 128, *run("all", width, 128, scenario))
        try:
            run("all", 128, 8, scenario)
        except ValueError as error:
            check(error.args[0] == ("all", "wrong image"), "wrong negative control")
        else:
            raise ValueError("overbroad replace_all passed")
    validate(results)


if __name__ == "__main__":
    main()
