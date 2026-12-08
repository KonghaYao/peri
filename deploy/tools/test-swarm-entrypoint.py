"""Run the Linux gateway entrypoint with a temporary volume and capture its exported ID."""
import concurrent.futures
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from uuid import UUID


@unittest.skipUnless(sys.platform.startswith("linux"), "requires the gateway's Linux utilities")
class GatewayIdentity(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.volume = Path(tmp.name)
        self.identity = self.volume / "machine-id"
        secret = self.volume / "secret"
        secret.write_text("{}")
        self.env = dict(os.environ, HOME=tmp.name, PERI_SWARM_SETTINGS_SECRET=str(secret),
                        PERI_SWARM_WORKSPACE_ROOT=str(self.volume / "workspace"))
        original = (Path(__file__).resolve().parents[1] / "images/peri-swarm-entrypoint.sh").read_text()
        gateway = "exec /usr/local/bin/peri-swarm"
        self.assertTrue(original.rstrip().endswith(gateway))
        self.script = self.volume / "entrypoint.sh"
        self.script.write_text(original.rstrip().removesuffix(gateway)
                               + 'printf "%s\\n" "$PERI_SWARM_MACHINE_ID"\n')

    def launch(self):
        result = subprocess.run(["sh", self.script], env=self.env, check=True,
                                capture_output=True, text=True, timeout=20)
        return str(UUID(result.stdout.strip()))

    def test_replicas_converge_and_restart_with_the_persisted_identity(self):
        for legacy_empty in (False, True):
            with self.subTest(legacy_empty=legacy_empty):
                if legacy_empty:
                    self.identity.write_text("")
                with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
                    starts = [pool.submit(self.launch) for _ in range(6)]
                    identities = {start.result() for start in starts}
                self.assertEqual(identities, {self.identity.read_text().strip()})
                persisted = self.identity.stat()
                self.assertIn(self.launch(), identities)
                self.assertEqual(self.identity.stat().st_ino, persisted.st_ino)
                self.assertEqual(self.identity.stat().st_mode & 0o777, 0o600)

    def test_nonempty_invalid_identity_is_preserved_and_rejected(self):
        self.identity.write_text("damaged")
        with self.assertRaises(subprocess.CalledProcessError) as caught:
            self.launch()
        self.assertIn("invalid machine id", caught.exception.stderr)
        self.assertEqual(self.identity.read_text(), "damaged")

    def test_generation_failure_does_not_publish_partial_bytes(self):
        tools = self.volume / "bin"
        tools.mkdir()
        cat = tools / "cat"
        cat.write_text("#!/bin/sh\nprintf partial\nexit 1\n")
        cat.chmod(0o755)
        self.env["PATH"] = str(tools) + os.pathsep + self.env["PATH"]
        with self.assertRaises(subprocess.CalledProcessError):
            self.launch()
        self.assertFalse(self.identity.exists())
        cat.unlink()
        self.assertEqual(self.launch(), self.identity.read_text().strip())


if __name__ == "__main__":
    unittest.main()
