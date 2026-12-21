#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
expected="$(sed 's/.*:v//' lean-toolchain)"
version="$(lake env lean --version)"
[[ "$version" == "Lean (version $expected,"* ]] || {
  echo "Expected Lean $expected, got $version" >&2
  exit 1
}
rustc --version
python3 scripts/audit.py
python3 scripts/test_audit.py
python3 H25/compare.py
python3 H25/gates.py
python3 H25/receive.py
