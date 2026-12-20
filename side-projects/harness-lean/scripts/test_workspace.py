"""Exercise the generator on a real offline workspace without touching Peri."""

import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


class WorkspaceTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        project = self.root / "side-projects/harness-lean"
        self.output = project / "Peri/Modules/Workspace.lean"
        self.output.parent.mkdir(parents=True)
        self.script = project / "scripts/workspace.py"
        self.script.parent.mkdir()
        shutil.copyfile(Path(__file__).with_name("workspace.py"), self.script)
        (self.root / "Cargo.toml").write_text("""
[workspace]
members = ["client", "dev-only"]
resolver = "2"

[workspace.dependencies]
box = { package = "peri-sandbox", path = "service" }
""")
        for directory, name in [("client", "client"), ("service", "peri-sandbox"),
                                ("helper", "helper"), ("dev-only", "dev-only")]:
            folder = self.root / directory
            (folder / "src").mkdir(parents=True)
            (folder / "src/lib.rs").touch()
            (folder / "Cargo.toml").write_text(
                f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n'
            )
        with (self.root / "client/Cargo.toml").open("a") as manifest:
            manifest.write("""
[dependencies]
registry = { package = "dev-only", version = "1" }
[target.'cfg(windows)'.dependencies]
box = { workspace = true, optional = true }
[build-dependencies]
helper = { path = "../helper" }
[dev-dependencies]
dev-only = { path = "../dev-only" }
""")

    def generate(self, *args, check=True):
        return subprocess.run(
            [sys.executable, self.script, *args], cwd=self.root,
            capture_output=True, text=True, check=check,
        )

    def test_declared_edges_and_drift(self):
        self.generate("--write")
        self.generate()
        data = self.output.read_text(encoding="utf-8")
        self.assertIn("(.client, .sandbox)", data)
        self.assertIn("(.client, .helper)", data)
        self.assertNotIn("(.client, .devOnly)", data)
        with (self.root / "helper/Cargo.toml").open("a") as manifest:
            manifest.write('[dependencies]\ndev-only = { path = "../dev-only" }\n')
        result = self.generate(check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("stale", result.stderr)
        self.assertEqual(self.output.read_text(encoding="utf-8"), data)

    def test_constructor_names_do_not_shadow_lean(self):
        # Both are legal Cargo names. One parses as a modifier, the other
        # would collide with Lean's automatically generated Crate.recOn.
        for name in ("peri-unsafe", "peri-rec-on"):
            pkg = self.root / name
            (pkg / "src").mkdir(parents=True)
            (pkg / "src/lib.rs").touch()
            (pkg / "Cargo.toml").write_text(f'[package]\nname = "{name}"\nversion = "1.0.0"\n')
            with (self.root / "helper/Cargo.toml").open("a") as manifest:
                manifest.write(f'[dependencies.{name}]\npath = "../{name}"\n')
        self.generate("--write")
        self.generate()
        data = self.output.read_text(encoding="utf-8")
        self.assertIn("(.helper, .pkg_unsafe)", data)
        self.assertIn("(.helper, .pkg_recOn)", data)


if __name__ == "__main__":
    unittest.main()
