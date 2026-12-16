"""Verify native Mini artifacts offline, without Cargo, mise or a running database."""

from contextlib import redirect_stdout
from hashlib import sha256
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tarfile
import tempfile
import tomllib
import unittest
from unittest.mock import patch
from zipfile import ZipFile

SCRIPTS = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("mini_native_package", SCRIPTS / "package-mini-native.py")
pack = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pack)

TARGETS = {"linux-x86_64": "linux-x64", "linux-aarch64": "linux-arm64"}
SIDECAR = {"bin/peri-resources/workflow/fixture/dist/peri-workflow.js": b"fixture",
           "bin/peri-resources/workflow/fixture/package.json": b"{}"}
SECRET = "test-only-never-distribute-this-value"


class ReleaseTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.bin = self.root / "inputs"
        self.bin.mkdir()
        self.binary = self.bin / "peri-swarm"
        shutil.copy("/bin/true", self.binary)
        self.out = self.root / "dist"
        self.version = "1.2.3"
        self.platform = "linux-" + os.uname().machine
        self.gateway = "peri-swarm-mini-" + self.platform
        self.tar = self.out / (self.gateway + ".tar.gz")
        self.zip = self.out / f"peri-mini-mise-{self.platform}.zip"

    def package(self, output=None):
        with patch.object(pack, "workflow", return_value=SIDECAR), redirect_stdout(io.StringIO()):
            pack.package(self.bin, self.version, self.platform, output or self.out)

    def test_reproducible_archives_and_checksums(self):
        self.package()
        other = self.root / "other"
        self.package(other)
        expected = {p.name + suffix for p in (self.tar, self.zip) for suffix in ("", ".sha256")}
        self.assertEqual({p.name for p in self.out.iterdir()}, expected)
        for name in expected:
            self.assertEqual((self.out / name).read_bytes(), (other / name).read_bytes())
        for path in (self.tar, self.zip):
            checksum = (self.out / (path.name + ".sha256")).read_text()
            self.assertEqual(checksum, f"{sha256(path.read_bytes()).hexdigest()}  {path.name}\n")

    def test_no_partial_publication_or_overwrite(self):
        self.out.mkdir()
        # Even a collision with the last file must prevent publication of the first.
        occupied = self.out / (self.tar.name + ".sha256")
        occupied.write_text("keep")
        with self.assertRaises(FileExistsError):
            self.package()
        self.assertEqual(list(self.out.iterdir()), [occupied])
        self.assertEqual(occupied.read_text(), "keep")
        occupied.unlink()
        self.zip.symlink_to("missing")
        with self.assertRaises(FileExistsError):
            self.package()
        self.assertEqual(list(self.out.iterdir()), [self.zip])
        self.assertTrue(self.zip.is_symlink())

    def test_only_expected_files_are_distributed(self):
        for name in ("settings.json", ".env", "install.sh", "supervisor.json", "peri-sandbox", "pgboxdb"):
            (self.bin / name).write_text(SECRET)
        with patch.dict(os.environ, PERI_SWARM_API_KEY=SECRET, PERI_SWARM_BUN_TOKEN=SECRET):
            self.package()
        programs = {"bin/peri-swarm", "bin/peri-swarm-mini"}
        allowed = programs | {"README.md", "VERSION", "LICENSE", "RMCP-LICENSE", "WORKFLOW-ENGINE-LICENSE",
                              "scripts/mini.py", "scripts/mini_pg.py", *SIDECAR}
        with tarfile.open(self.tar) as archive:
            self.assertEqual(archive.getnames(), sorted(f"{self.gateway}/{name}" for name in allowed))
            for member in archive:
                self.assertTrue(member.isfile())
                name = member.name.split("/", 1)[1]
                self.assertEqual(member.mode, 0o755 if name in programs else 0o644)
                self.assertNotIn(SECRET.encode(), archive.extractfile(member).read())
        with ZipFile(self.zip) as bundle:
            self.assertEqual(bundle.namelist(), sorted([
                "README.md", "runtime/settings.example.json", "runtime/" + self.tar.name,
                "runtime/mise.toml", "runtime/mise.lock", "sandbox/mise.toml", "sandbox/mise.lock",
            ]))
            for item in bundle.infolist():
                self.assertTrue(stat.S_ISREG(item.external_attr >> 16))
                data = bundle.read(item)
                self.assertNotIn(SECRET.encode(), data)
                self.assertNotIn(str(self.root).encode(), data)
            self.assertEqual(bundle.read("runtime/" + self.tar.name), self.tar.read_bytes())
            settings = json.loads(bundle.read("runtime/settings.example.json"))
            self.assertEqual(settings["config"]["providers"][0]["apiKey"], "REPLACE-WITH-PROVIDER-KEY")

    def check_profile(self, files, role, platform, local=None):
        target = TARGETS[platform]
        config = tomllib.loads(files[role + "/mise.toml"].decode())
        lock = tomllib.loads(files[role + "/mise.lock"].decode())
        self.assertEqual(lock["lockfile_version"], 5)
        self.assertFalse(config["settings"]["auto_install"])
        self.assertFalse({"PERI_SWARM_API_KEY", "PERI_SWARM_BUN_TOKEN"} & config["env"].keys())
        names = {"http:peri-sandbox"} if role == "sandbox" else {
            "node", "python", "http:pgboxdb", "http:peri-swarm-mini"}
        self.assertEqual(set(config["tools"]), names)
        self.assertEqual(set(lock["tools"]), names)
        for name in names:
            tool = config["tools"][name]
            pinned, = lock["tools"][name]
            self.assertEqual(tool["version"], pinned["version"])
            self.assertEqual(pinned["specifiers"], [tool["version"]])
            key = "platforms." + target
            self.assertEqual({k for k in pinned if k.startswith("platforms.")}, {key})
            entry = pinned[key]
            self.assertRegex(entry["checksum"], r"^sha256:[a-f0-9]{64}$")
            if name.startswith("http:"):
                self.assertEqual(tool["platforms"], {target: entry})
            if name == "http:peri-swarm-mini":
                filename, digest = local
                self.assertEqual(tool["version"], f"{self.version}+{digest[:12]}")
                self.assertEqual((tool["strip_components"], tool["bin_path"]), (1, "bin"))
                self.assertEqual(entry, {"url": "file://{{config_root | urlencode}}/" + filename,
                                         "checksum": "sha256:" + digest})
                continue
            source = "mise.mini.lock" if name.startswith("http:") else "mise.lock"
            upstream, = tomllib.loads((pack.ROOT / source).read_text())["tools"][name]
            self.assertEqual(pinned, {k: v for k, v in upstream.items()
                                      if not k.startswith("platforms.") or k == key})
            if name == "http:peri-sandbox":
                self.assertEqual(entry["url"], "https://github.com/KonghaYao/peri/releases/download/"
                                 f"peri-sandbox-v{tool['version']}/peri-sandbox-{platform}.tar.gz")

    def test_mise_profiles_project_the_target_locks(self):
        self.package()
        digest = sha256(self.tar.read_bytes()).hexdigest()
        with ZipFile(self.zip) as bundle:
            files = {k: bundle.read(k) for k in bundle.namelist() if k.endswith((".toml", ".lock"))}
        self.check_profile(files, "runtime", self.platform, (self.tar.name, digest))
        self.check_profile(files, "sandbox", self.platform)
        # Exercise the other platform's lock selection without cross-running an ELF.
        other, = TARGETS.keys() - {self.platform}
        name = f"peri-swarm-mini-{other}.tar.gz"
        local = ("peri-swarm-mini", self.version, name, digest, "bin")
        self.check_profile(pack.profile("runtime", other, local), "runtime", other, (name, digest))
        self.check_profile(pack.profile("sandbox", other), "sandbox", other)

    def test_stale_or_broken_upstream_locks_prevent_publication(self):
        read = pack.read
        raw = read(pack.ROOT, "mise.mini.lock")
        sandbox, = tomllib.loads(raw.decode())["tools"]["http:peri-sandbox"]
        target = sandbox["platforms." + TARGETS[self.platform]]
        for original, replacement, error in (
            (sandbox["version"], "999.0.0", "Lock out of date"),
            (target["checksum"], "sha256:invalid", "Missing SHA-256"),
            (target["url"], "https://example.invalid/other.tar.gz", "Platform lock out of date"),
        ):
            changed = raw.replace(original.encode(), replacement.encode())

            def fixture(root, name):
                return changed if name == "mise.mini.lock" else read(root, name)

            with self.subTest(error=error), patch.object(pack, "read", side_effect=fixture):
                with self.assertRaisesRegex(ValueError, error):
                    self.package()
                self.assertFalse(self.out.exists() and any(self.out.iterdir()))

    def test_launcher_fails_closed_on_incomplete_install(self):
        self.package()
        with tarfile.open(self.tar) as archive:
            archive.extractall(self.root, filter="data")
        launcher = self.root / self.gateway / "bin/peri-swarm-mini"
        self.assertEqual(subprocess.check_output([launcher, "--version"], text=True).strip(),
                         f"peri-swarm-mini {self.version}")
        env = {"HOME": str(self.root), "PATH": str(self.bin) + os.pathsep + os.environ["PATH"]}

        def rejected(command, message):
            result = subprocess.run([launcher, command], env=env, capture_output=True, text=True, timeout=5)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(message, result.stderr)
            self.assertFalse((self.root / ".local").exists())

        for command in ("up", "preflight"):
            rejected(command, "PERI_MINI_SANDBOX_URL")
        env["PERI_MINI_SANDBOX_URL"] = "http://127.0.0.1:8081"
        binary = launcher.with_name("peri-swarm")
        binary.chmod(0o644)
        rejected("preflight", "Missing packaged")
        binary.unlink()
        rejected("preflight", "Missing packaged")
        binary.symlink_to(self.binary)
        rejected("preflight", "Missing packaged")

    def test_invalid_programs_are_rejected_before_publication(self):
        self.binary.chmod(0o644)
        with self.assertRaisesRegex(ValueError, "ELF"):
            self.package()
        self.binary.chmod(0o755)
        self.platform, = TARGETS.keys() - {self.platform}
        with self.assertRaisesRegex(ValueError, "ELF"):
            self.package()
        self.binary.unlink()
        with self.assertRaisesRegex(ValueError, "release input"):
            self.package()
        self.binary.symlink_to("/bin/true")
        with self.assertRaisesRegex(ValueError, "release input"):
            self.package()
        self.assertFalse(self.out.exists())

    def test_reject_bad_version_and_tampered_workflow(self):
        self.version = "1.2.3\nextra"
        with self.assertRaisesRegex(ValueError, "version"):
            self.package()
        expected = subprocess.check_output([
            "bash", "-euc", 'source scripts/lib/workflow-identity.sh; workflow_identity_load; '
            'echo "$workflow_sidecar_dir/$workflow_identity/$workflow_entry_rel"'
        ], cwd=pack.ROOT, text=True).strip()
        entry = self.bin / expected
        entry.parent.mkdir(parents=True)
        entry.write_text("unexpected script")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            pack.workflow(self.bin)

    def client(self, names, execute=True):
        source = self.bin / "peri-nsh.tar.gz"
        with tarfile.open(source, "w:gz") as archive:
            for path in names:
                entry = tarfile.TarInfo("nsh/" + path)
                entry.mode = 0o755 if execute else 0o644
                entry.size = 1
                archive.addfile(entry, io.BytesIO(b"x"))
        with redirect_stdout(io.StringIO()):
            pack.package_client(source, self.version, self.platform, self.out)
        return source.read_bytes()

    def test_client_pins_original_tar_and_has_no_server_dependency(self):
        data = self.client(["start.mjs", "tui/peri-nsh", "web/index.html"])
        with ZipFile(self.out / f"peri-nsh-mise-{self.platform}.zip") as bundle:
            self.assertEqual(bundle.read("client/peri-nsh.tar.gz"), data)
            conf = tomllib.loads(bundle.read("client/mise.toml").decode())
            lock = tomllib.loads(bundle.read("client/mise.lock").decode())
            self.assertEqual(set(conf["tasks"]), {"bridge", "tui"})
            self.assertEqual(set(lock["tools"]), {"node", "http:peri-nsh"})
            target = TARGETS[self.platform]
            local = lock["tools"]["http:peri-nsh"][0]["platforms." + target]
            self.assertEqual(local["checksum"], "sha256:" + sha256(data).hexdigest())
            self.assertEqual(local, conf["tools"]["http:peri-nsh"]["platforms"][target])

    def test_client_rejects_malformed_archives(self):
        pair = ["start.mjs", "tui/peri-nsh"]
        for entries, execute in [(pair, False), (pair[:1], True), (pair + ["../outside"], True),
                                 (pair + ["start.mjs"], True)]:
            with self.assertRaisesRegex(ValueError, "NSH"):
                self.client(entries, execute)
            self.assertFalse(self.out.exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)
