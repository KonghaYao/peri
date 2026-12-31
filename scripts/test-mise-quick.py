"""Exercise mise run quick with the real change selector and no Rust builds."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]


def clippy(*scope):
    return ["clippy", "--locked", "--no-deps", "--profile", "test", *scope, "--", "-D", "warnings"]


def nextest(scope, *filters):
    return ["nextest", "run", "--locked", "--no-tests", "fail", *scope, "--", *filters]


class QuickTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="mise quick ")
        self.addCleanup(tmp.cleanup)
        self.repo = Path(tmp.name).resolve()
        (self.repo / "mise.toml").touch()
        for path in ("mise-tasks/quick", "scripts/changed-crate-args.sh"):
            dest = self.repo / path
            dest.parent.mkdir()
            shutil.copy2(ROOT / path, dest)

        # Different directory and package names, plus a dependent to catch scope expansion.
        self.packages = [
            {"name": "peri-mcp-web", "manifest_path": str(self.repo / "mcp-packages/web/Cargo.toml"),
             "dependencies": []},
            {"name": "peri-middlewares", "manifest_path": str(self.repo / "peri-middlewares/Cargo.toml"),
             "dependencies": [{"name": "peri-mcp-web"}]},
        ]
        cargo = self.repo / "cargo"
        cargo.write_text('#!/bin/sh\n[ "$1" = metadata ] || exit 99\nprintf "%s\\n" "$QUICK_METADATA"\n')
        cargo.chmod(0o755)
        stub = self.repo / "scripts/cargo-rmcp-patched.sh"
        stub.write_text(r'''#!/usr/bin/env bash
printf '%s\0' "$@" '' >> "$QUICK_RECORD"
if [[ "$1" == nextest && "${!#}" == missing ]]; then exit 4; fi
if [[ "$1" == "$FAIL_STEP" ]]; then exit 37; fi
''')
        stub.chmod(0o755)
        self.record = self.repo / "record"

    def quick(self, *args, changed="mcp-packages/web/src/lib.rs", fail="", ok=True):
        self.record.write_text("")
        env = {
            **os.environ,
            "MISE_TRUSTED_CONFIG_PATHS": str(self.repo),
            "MISE_TASK_RUN_AUTO_INSTALL": "false",
            "MISE_AUTO_INSTALL": "false",
            "PATH": str(self.repo) + os.pathsep + os.environ["PATH"],
            "CHANGED_DIFF_FILES": changed,
            "QUICK_METADATA": json.dumps({"packages": self.packages}),
            "QUICK_RECORD": str(self.record),
            "FAIL_STEP": fail,
        }
        result = subprocess.run(["mise", "run", "quick", "--", *args], cwd=self.repo,
                                env=env, text=True, capture_output=True, timeout=20)
        self.output = result.stdout + result.stderr
        self.assertEqual(result.returncode == 0, ok, self.output)
        return [row.split("\0") for row in self.record.read_text().split("\0\0") if row]

    def test_default_checks_direct_library_only(self):
        scope = ["-p", "peri-mcp-web", "--lib"]
        self.assertEqual(self.quick(), [clippy(*scope), nextest(scope)])

    def test_explicit_packages_and_exact_filter(self):
        scope = ["-p", "peri-model", "-p", "peri-agent", "--lib"]
        name = "module::test with spaces"
        self.assertEqual(self.quick(*scope, "--test-only", "--exact", name, changed="Cargo.lock"),
                         [nextest(scope, "--exact", name)])

    def test_named_targets(self):
        for kind, name in (("--bin", "peri"), ("--test", "it")):
            with self.subTest(kind=kind):
                scope = ["-p", "peri-tui", kind, name]
                self.assertEqual(self.quick(*scope, "needle"),
                                 [clippy(*scope), nextest(scope, "needle")])

    def test_shared_inputs_and_no_owned_files(self):
        for path in ("Cargo.lock", "scripts/prepare-peri-srt-patch.sh", "scripts/prepare-patch-cache.py"):
            with self.subTest(path=path):
                self.assertEqual(self.quick("--lint-only", changed=path),
                                 [clippy("--workspace", "--lib")])
        self.assertEqual(self.quick(changed="docs/README.md", ok=False), [])
        self.assertIn("-p", self.output)

    def test_no_matches_and_subprocess_errors_fail(self):
        self.assertEqual(self.quick("--test-only", "missing", ok=False),
                         [nextest(["-p", "peri-mcp-web", "--lib"], "missing")])
        for step in ("clippy", "nextest"):
            with self.subTest(step=step):
                calls = self.quick(fail=step, ok=False)
                self.assertEqual(calls[-1][0], step)

    def test_invalid_options_stop_before_cargo(self):
        for args in (("--lib", "--bin", "peri"), ("--test-only", "--lint-only"),
                     ("--exact",), ("--lint-only", "needle"), ("-p", ""), ("--test", ""), ("--bin", "")):
            with self.subTest(args=args):
                self.assertEqual(self.quick(*args, ok=False), [])


if __name__ == "__main__":
    unittest.main()
