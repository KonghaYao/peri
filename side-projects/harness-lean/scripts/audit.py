"""Rebuild AgentKernel and its research consumers, audit their import trees, and verify #print axioms output."""

import argparse
import re
import subprocess
import sys


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verbose", action="store_true", help="show each theorem and its axioms")
    args = parser.parse_args()
    # Building here also covers standalone invocations after the source changed.
    build = subprocess.run(["lake", "build", "AgentKernel", "H07", "H26", "H27", "H30", "H31", "H32", "H33"])
    if build.returncode:
        return build.returncode
    result = subprocess.run(
        ["lake", "env", "lean", "-DwarningAsError=true", "scripts/Audit.lean"],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, encoding="utf-8",
    )
    if result.returncode or args.verbose:
        print(result.stdout, end="")
    if result.returncode:
        return result.returncode
    summaries = re.findall(
        r"^audited (\d+) modules, (\d+) safe declarations, (\d+) theorem constants$",
        result.stdout, re.MULTILINE,
    )
    records = re.findall(
        r"^'.*' (?:does not depend on any axioms|depends on axioms: \[.*\])$",
        result.stdout, re.MULTILINE,
    )
    if len(summaries) != 1 or not records or len(records) != int(summaries[0][2]):
        sys.exit(f"Missing audit output: {len(records)} #print axioms records, summary {summaries}")
    if not args.verbose:
        for line in result.stdout.splitlines():
            if line.startswith("H07 closure:"):
                print(line)
    modules, checked, _ = summaries[0]
    print(f"Audit passed: {modules} modules, {checked} safe declarations, "
          f"{len(records)} #print axioms records (including generated theorems)")


if __name__ == "__main__":
    sys.exit(main())
