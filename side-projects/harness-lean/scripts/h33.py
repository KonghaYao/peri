"""Rebuild and run the H07 verification matrix. No live provider or external DB."""
import argparse
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def run(*cmd):
    print("+", *cmd, flush=True)
    subprocess.run(cmd, cwd=ROOT, check=True, timeout=600)


def check(script, *args):
    run(sys.executable, "-B", f"scripts/{script}.py", *args)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--peri", type=Path, help="also exercise this local Linux release in temporary homes")
    parser.add_argument("--postgres", action="store_true", help="also run local PostgreSQL in single-user mode")
    args = parser.parse_args()
    run("git", "rev-parse", "HEAD")
    run("rustc", "--version")
    run("bash", "check.sh")
    for script in ("intake", "prefix", "long_context", "mq_recovery", "queue_safety"):
        check(script)
    check("durable_stop_sql", ROOT.parents[1])
    for script in ("h33_control", "h33_queue", "h33_history", "h33_durable"):
        check(script)
    if args.postgres:
        check("h33_postgres")
    if args.peri:
        binary = args.peri.resolve(strict=True)
        for script in ("h33_process", "durable_pending", "durable_pty"):
            check(script, binary)
        # The legacy script deliberately exits successfully on a reproduced
        # counterexample. Require five comparisons and check the labels here.
        family = subprocess.run([sys.executable, "-B", "scripts/durable_family.py", binary],
                                text=True, stdout=subprocess.PIPE, cwd=ROOT, check=True)
        print(family.stdout, end="")
        labels = [line.split()[0] for line in family.stdout.splitlines()
                  if line.strip().startswith(("MATCH ", "COUNTEREXAMPLE "))]
        if labels != ["MATCH"] * 5:
            raise ValueError(f"family result diverged or missing: {labels}")
