"""Exercise the public launchers through real mise, stopping at the Cargo boundary."""
import json
import os
from pathlib import Path
import pty
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]


class DevLaunchers(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.caller = Path(tmp.name).resolve()
        self.repo = self.caller / "checkout with spaces"
        self.workspace = self.repo / "selected workspace"
        self.workspace.mkdir(parents=True)
        (self.repo / "scripts").mkdir()
        for path in ("dev.sh", "dev-tui.sh", "mise.toml", "mise-tasks/dev", "mise-tasks/dev-tui"):
            dest = self.repo / path
            dest.parent.mkdir(exist_ok=True)
            shutil.copy2(ROOT / path, dest)
        self.record = self.caller / "launch.json"
        # Pin-matching sidecar only: stale sibling dirs must not be selected.
        # Identity = first 12 hex of WORKFLOW_ENTRY_SHA256 (same as Rust).
        pin = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789"
        identity = pin[:12]
        artifact_rs = self.repo / "peri-workflow/src/runner/artifact.rs"
        artifact_rs.parent.mkdir(parents=True)
        artifact_rs.write_text(
            f'const WORKFLOW_ENTRY_SHA256: &str =\n    "{pin}";\n'
        )
        stale = (
            self.repo / "dist/workflow-sidecar/peri-resources/workflow/zzzzzzzzzzzz"
        )
        stale.mkdir(parents=True)
        (stale / "package.json").write_text("{}\n")
        self.artifact = (
            self.repo / "dist/workflow-sidecar/peri-resources/workflow" / identity
        )
        self.artifact.mkdir(parents=True)
        (self.artifact / "package.json").write_text("{}\n")
        stub = self.repo / "scripts/cargo-rmcp-patched.sh"
        stub.write_text(
            '#!/usr/bin/env python3\n'
            'import json, os, sys\n'
            'with open(os.environ["LAUNCH_RECORD"], "w") as f:\n'
            '    json.dump([os.getcwd(), sys.argv[1:], os.getenv("FROM_DOTENV"),\n'
            '               [os.isatty(fd) for fd in (0, 1, 2)],\n'
            '               os.getenv("PERI_WORKFLOW_ARTIFACT_DIR")], f)\n'
            'sys.exit(int(os.getenv("PROBE_EXIT", "0")))\n'
        )
        stub.chmod(0o755)
        self.env = {
            **os.environ,
            "LAUNCH_RECORD": str(self.record),
            "MISE_TRUSTED_CONFIG_PATHS": str(self.repo),
            "MISE_TASK_RUN_AUTO_INSTALL": "false",
            "MISE_AUTO_INSTALL": "false",
        }

    def test_mise_dev_and_compatibility_launcher(self):
        (self.repo / ".env").write_text('FROM_DOTENV="root value"\nRUST_LOG_FILE="logs/peri.log"\n')
        args = ["--cwd=selected workspace", "--model", "two words", "", "$literal;*"]
        for launcher in (["mise", "-C", str(self.repo), "run", "dev", "--"], [self.repo / "dev.sh"]):
            with self.subTest(launcher=launcher):
                subprocess.run([*launcher, *args], env=self.env, cwd=self.caller, check=True)
                cwd, argv, value, _, artifact = json.loads(self.record.read_text())
                self.assertEqual(cwd, str(self.workspace))
                self.assertEqual(argv, ["run", "--locked", "--manifest-path", str(self.repo / "Cargo.toml"),
                                        "-p", "peri-tui", "--", *args[1:]])
                self.assertEqual(value, "root value")
                self.assertEqual(artifact, str(self.artifact))
                self.assertTrue((self.workspace / "logs").is_dir())

    def test_storybook_keeps_terminal_and_callers_directory(self):
        for launcher in (["mise", "-C", str(self.repo), "run", "dev:tui", "--"], [self.repo / "dev-tui.sh"]):
            with self.subTest(launcher=launcher):
                master, slave = pty.openpty()
                try:
                    result = subprocess.run([*launcher, "--dump", "two words"], cwd=self.caller,
                                            env={**self.env, "PROBE_EXIT": "37"},
                                            stdin=slave, stdout=slave, stderr=slave, timeout=20)
                finally:
                    os.close(slave)
                    os.close(master)
                self.assertEqual(result.returncode, 37)
                cwd, argv, _, tty, _ = json.loads(self.record.read_text())
                self.assertEqual(cwd, str(self.caller))
                self.assertEqual(argv[-5:], ["--bin", "storybook", "--", "--dump", "two words"])
                self.assertEqual(tty, [True, True, True])

    def test_missing_workspace_stops_before_cargo(self):
        result = subprocess.run([self.repo / "dev.sh", "--cwd=missing"], env=self.env,
                                cwd=self.caller, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"missing", result.stderr)
        self.assertFalse(self.record.exists())


if __name__ == "__main__":
    unittest.main()
