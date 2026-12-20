"""Render the checked Lean experiment. Python does not calculate any scores."""

import argparse
import difflib
from pathlib import Path
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "Results.md"


def main():
    parser = argparse.ArgumentParser()
    modes = parser.add_mutually_exclusive_group(required=True)
    modes.add_argument("--write", action="store_true")
    modes.add_argument("--check", action="store_true")
    args = parser.parse_args()
    subprocess.run(["lake", "build", "Peri.Comparison.Scenarios"], cwd=ROOT, check=True)
    result = subprocess.run(
        ["lake", "env", "lean", "-DwarningAsError=true", "--stdin"],
        cwd=ROOT, input=(
            "import Peri.Comparison.Scenarios\nopen Peri.Comparison\n"
            "#guard checked\n#eval IO.println report\n"
        ),
        encoding="utf-8", stdout=subprocess.PIPE,
    )
    report = result.stdout.rstrip() + "\n"
    if result.returncode or not report.startswith("# "):
        sys.exit("Unexpected Lean output\n" + report)
    if args.write:
        OUTPUT.write_text(report, encoding="utf-8")
    else:
        prior = OUTPUT.read_text(encoding="utf-8") if OUTPUT.exists() else ""
        if prior != report:
            sys.stderr.writelines(difflib.unified_diff(
                prior.splitlines(True), report.splitlines(True), "Results.md", "Lean",
            ))
            sys.exit("Review changes and run python3 scripts/report.py --write")


if __name__ == "__main__":
    main()
