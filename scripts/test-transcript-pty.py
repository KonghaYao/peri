#!/usr/bin/env python3
"""Run the opt-in AppShell fixture through a real Linux PTY and pyte emulator.

Usage: python3 scripts/test-transcript-pty.py TEST_EXECUTABLE OUTPUT_DIRECTORY [CASE_FILTER]
Requires pyte==0.8.2 and Pillow (pip install pyte==0.8.2 Pillow). Does not contact providers or modify user data.
"""

import hashlib
import json
import os
from datetime import datetime, timezone
import sys
from pathlib import Path
from transcript_pty_cases import case, process_case
from transcript_pty_rich_cases import rich_case, image_case


def main():
    binary, output = sys.argv[1:3]
    report = []
    case_filter = sys.argv[3] if len(sys.argv) > 3 else ""
    output_path = Path(output)
    output_path.mkdir(parents=True, exist_ok=True)
    with open(binary, "rb") as executable:
        binary_sha256 = hashlib.file_digest(executable, "sha256").hexdigest()
    metadata = dict(
        binary=str(Path(binary).resolve()),
        binary_sha256=binary_sha256,
        started_at=datetime.now(timezone.utc).isoformat(),
        case_filter=case_filter,
        continuation_anchor=os.environ.get("PERI_PTY_CONTINUATION_ANCHOR") == "1",
        python=sys.version,
    )
    (output_path / "run-metadata.json").write_text(json.dumps(metadata, indent=2))
    report_path = output_path / (
        "report-" + case_filter + ".json" if case_filter else "report.json"
    )

    def record(result):
        report.append(result)
        report_path.write_text(json.dumps(report, indent=2))

    for detail in [False, True]:
        for no_color in [False, True]:
            name = f'{"detail" if detail else "main"}-{"mono" if no_color else "color"}'
            if case_filter in name:
                record(case(binary, output, detail, no_color))
    for no_color in [False, True]:
        if case_filter in "detail-rich-" + ("mono" if no_color else "color"):
            record(rich_case(binary, output, no_color))
    for no_color in [False, True]:
        if case_filter in "detail-image-" + ("mono" if no_color else "color"):
            record(image_case(binary, output, no_color))
    for no_color in [False, True]:
        if case_filter in "detail-tool-image-" + ("mono" if no_color else "color"):
            record(image_case(binary, output, no_color, origin="tool"))
    if case_filter in "detail-process":
        record(process_case(binary, output))
    if not report:
        raise ValueError(f"No acceptance cases match {case_filter!r}")
    summary = [
        dict(
            case=r["case"],
            passed=r["passed"],
            failed=[c for c in r["checks"] if not c["passed"]],
        )
        for r in report
    ]
    print(json.dumps(summary, indent=2))
    sys.exit(0 if all(r["passed"] for r in report) else 1)


if __name__ == "__main__":
    main()
