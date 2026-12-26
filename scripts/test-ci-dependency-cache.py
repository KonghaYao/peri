"""区分工作区引用、外部锁定包和真实编译输入。"""

from pathlib import Path
import runpy
import shutil
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
dependency_key = runpy.run_path(str(ROOT / "scripts/ci-dependency-cache.py"))["dependency_key"]
LOCK = """version = 4
[[package]]
name = "internal"
version = "0.1.0"
dependencies = ["a"]
[[package]]
name = "a"
version = "1.0.0"
source = "registry+https://example.org/index"
checksum = "abc"
[[package]]
name = "b"
version = "2.0.0"
source = "git+https://example.org/b#123"
"""


class DependencyCacheTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        for name in ("rust-toolchain.toml", "scripts/cargo-rmcp-patched.sh",
                     "scripts/ci-materialize-patches.sh", "scripts/prepare-peri-srt-patch.sh",
                     "scripts/prepare-patch-cache.py", ".cargo/config.toml"):
            (self.root / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, self.root / name)
        (self.root / "Cargo.toml").write_text('[workspace]\nresolver = "3"\n')
        self.lock = self.root / "Cargo.lock"
        self.lock.write_text(LOCK)

    def key(self, env=None, rustc="rustc A", cargo="cargo A"):
        return dependency_key(self.root, env or {}, rustc, cargo)

    def test_internal_package_reuses_existing_dependency(self):
        baseline = self.key()
        self.lock.write_text(LOCK.replace('["a"]', '["a", "b"]').replace("0.1.0", "0.2.0"))
        (self.root / "internal").mkdir()
        (self.root / "internal/Cargo.toml").write_text('[dependencies]\nb = "2"\n')
        self.assertEqual(baseline, self.key({"GITHUB_SHA": "other", "CARGO_REGISTRY_TOKEN": "rotated"}))

    def test_external_package_identity_and_dependencies(self):
        baseline = self.key()
        for old, new in (("1.0.0", "1.0.1"), ("abc", "def"), ("#123", "#456"),
                         ('"abc"', '"abc"\ndependencies = ["b"]')):
            with self.subTest(old):
                self.lock.write_text(LOCK.replace(old, new))
                self.assertNotEqual(baseline, self.key())
        self.lock.write_text(LOCK.replace("version = 4", "version = 5"))
        with self.assertRaises(ValueError):
            self.key()

    def test_toolchain_and_linker(self):
        baseline = self.key()
        self.assertNotEqual(baseline, self.key(rustc="rustc B"))
        self.assertNotEqual(baseline, self.key(cargo="cargo B"))
        for name in ("RUSTFLAGS", "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER",
                     "CARGO_PROFILE_TEST_DEBUG", "CC", "VCTOOLSVERSION", "ImageOS"):
            with self.subTest(name):
                self.assertNotEqual(baseline, self.key({name: "changed"}))

    def test_config_profile_and_patch(self):
        (self.root / "patches").mkdir()
        for name, data in ((".cargo/config.toml", "changed"), ("patches/new.patch", "fix"),
                           ("scripts/ci-materialize-patches.sh", "changed"),
                           ("Cargo.toml", "[workspace]\n[profile.release]\nlto = true\n")):
            with self.subTest(name):
                baseline = self.key()
                (self.root / name).write_text(data)
                self.assertNotEqual(baseline, self.key())


if __name__ == "__main__":
    unittest.main()
