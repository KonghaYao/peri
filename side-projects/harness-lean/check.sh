#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"

python3 scripts/test_workspace.py
python3 scripts/workspace.py

# Elan resolves lean-toolchain in this directory. Check standalone installs too.
expected="$(sed 's/.*:v//' lean-toolchain)"
if ! command -v lake >/dev/null; then
  echo "Install Elan or the Lean toolchain in lean-toolchain to run this task." >&2
  exit 1
fi
version="$(lake env lean --version)"
if [[ "$version" != "Lean (version $expected,"* ]]; then
  echo "Expected Lean $expected, got $version" >&2
  exit 1
fi
lake build

# Lake caches the root by its imports. Recheck the directory and the root module
# even when an unimported file was added after the last successful build.
printf 'import Peri\n#audit_peri\n' | lake env lean -DwarningAsError=true --stdin
python3 scripts/report.py --check
