#!/usr/bin/env python3
"""Regression tests for the patched dependency cache helper."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest


REPO_ROOT = Path(__file__).resolve().parent.parent
HELPER = REPO_ROOT / "scripts" / "prepare-patch-cache.py"


class PreparePatchCacheTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="peri-patch-cache-test-")
        root = Path(self.temporary.name)
        self.upstream = root / "upstream"
        self.cache = root / "cache"
        self.upstream.mkdir()
        home = root / "home"
        home.mkdir()
        git_config = root / "gitconfig"
        git_config.write_text("", encoding="utf-8")
        env = os.environ.copy()
        env.update(
            {
                "HOME": str(home),
                "USERPROFILE": str(home),
                "XDG_CONFIG_HOME": str(root / "xdg-config"),
                "GIT_CONFIG_GLOBAL": str(git_config),
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_TERMINAL_PROMPT": "0",
                "GIT_AUTHOR_NAME": "Peri Test",
                "GIT_AUTHOR_EMAIL": "peri-test@example.invalid",
                "GIT_COMMITTER_NAME": "Peri Test",
                "GIT_COMMITTER_EMAIL": "peri-test@example.invalid",
            }
        )
        self.env = env
        subprocess.run(
            ["git", "init", "-q"], cwd=self.upstream, env=self.env, check=True
        )
        source = self.upstream / "hello.txt"
        source.write_text("old\n", encoding="utf-8")
        subprocess.run(
            ["git", "-C", str(self.upstream), "add", "hello.txt"],
            env=self.env,
            check=True,
        )
        subprocess.run(
            ["git", "-C", str(self.upstream), "commit", "-q", "-m", "initial"],
            env=self.env,
            check=True,
        )
        self.revision = subprocess.check_output(
            ["git", "-C", str(self.upstream), "rev-parse", "HEAD"],
            env=self.env,
            text=True,
        ).strip()
        subprocess.run(
            [
                "git",
                "-C",
                str(self.upstream),
                "config",
                "uploadpack.allowAnySHA1InWant",
                "true",
            ],
            env=self.env,
            check=True,
        )
        source.write_text("new\n", encoding="utf-8")
        diff = subprocess.check_output(
            ["git", "-C", str(self.upstream), "diff"], env=self.env, text=True
        )
        source.write_text("old\n", encoding="utf-8")
        self.patch_file = root / "change.patch"
        self.patch_file.write_text(diff, encoding="utf-8")
        self.patch_id = "a" * 64

    def tearDown(self):
        self.temporary.cleanup()

    def helper_command(self):
        return [
            sys.executable,
            str(HELPER),
            "--cache-dir",
            str(self.cache),
            "--patch-id",
            self.patch_id,
            "--patch-file",
            str(self.patch_file),
            "--repo-url",
            str(self.upstream),
            "--revision",
            self.revision,
            "--label",
            "test",
        ]

    def assert_checkout_ready(self):
        checkout = self.cache / self.patch_id
        self.assertEqual(
            (checkout / ".peri-patch-sha256").read_text(encoding="utf-8").strip(),
            self.patch_id,
        )
        self.assertEqual(
            (checkout / "hello.txt").read_text(encoding="utf-8"), "new\n"
        )
        reverse = subprocess.run(
            [
                "git",
                "-C",
                str(checkout),
                "apply",
                "--check",
                "--reverse",
                str(self.patch_file),
            ],
            capture_output=True,
            text=True,
            env=self.env,
        )
        self.assertEqual(reverse.returncode, 0, reverse.stderr)

    def test_fixture_isolates_git_configuration(self):
        hostile_home = Path(self.temporary.name) / "hostile-home"
        hostile_home.mkdir()
        (hostile_home / ".gitconfig").write_text(
            "[commit]\n\tgpgsign = true\n[gpg]\n\tprogram = /nonexistent\n",
            encoding="utf-8",
        )
        env = self.env.copy()
        env["HOME"] = str(hostile_home)
        env["USERPROFILE"] = str(hostile_home)
        result = subprocess.run(
            ["git", "-C", str(self.upstream), "config", "--get", "commit.gpgsign"],
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertEqual(result.stdout, "")

    def test_builds_then_reuses_cache(self):
        for _ in range(2):
            result = subprocess.run(
                self.helper_command(),
                capture_output=True,
                text=True,
                timeout=30,
                env=self.env,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assert_checkout_ready()

    def test_recovers_legacy_lock_directory(self):
        self.cache.mkdir(parents=True)
        stale_lock = self.cache / "prepare.lock"
        stale_lock.mkdir()
        (stale_lock / "owner").write_text("999999 dead-host\n", encoding="utf-8")
        result = subprocess.run(
            self.helper_command(),
            capture_output=True,
            text=True,
            timeout=30,
            env=self.env,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(stale_lock.is_dir())
        self.assert_checkout_ready()

    def test_killed_lock_holder_does_not_block_cache(self):
        self.cache.mkdir(parents=True)
        lock_path = self.cache / "prepare.lock"
        ready = self.cache / "holder-ready"
        holder_code = """
import os, sys, time
fd = os.open(sys.argv[1], os.O_RDWR | os.O_CREAT, 0o644)
if os.fstat(fd).st_size == 0:
    os.write(fd, b"\\0")
if os.name == "nt":
    import msvcrt
    os.lseek(fd, 0, os.SEEK_SET)
    msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
else:
    import fcntl
    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
open(sys.argv[2], "w").close()
time.sleep(60)
"""
        holder = subprocess.Popen(
            [sys.executable, "-c", holder_code, str(lock_path), str(ready)],
            env=self.env,
        )
        try:
            deadline = time.monotonic() + 10
            while not ready.exists():
                self.assertLess(time.monotonic(), deadline, "lock holder did not start")
                time.sleep(0.05)
            holder.kill()
            holder.wait(timeout=10)
        finally:
            if holder.poll() is None:
                holder.kill()
                holder.wait(timeout=10)
        started = time.monotonic()
        result = subprocess.run(
            self.helper_command(),
            capture_output=True,
            text=True,
            timeout=30,
            env=self.env,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertLess(time.monotonic() - started, 10)
        self.assert_checkout_ready()

    def test_concurrent_builders_publish_one_usable_cache(self):
        first = subprocess.Popen(
            self.helper_command(),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=self.env,
        )
        second = subprocess.Popen(
            self.helper_command(),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=self.env,
        )
        for process in (first, second):
            _, stderr = process.communicate(timeout=60)
            self.assertEqual(process.returncode, 0, stderr)
        self.assert_checkout_ready()


if __name__ == "__main__":
    unittest.main()
