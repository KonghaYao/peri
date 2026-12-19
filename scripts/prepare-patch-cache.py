#!/usr/bin/env python3
"""Prepare a patched dependency checkout under a cross-platform OS file lock.

The lock lives in a lock file held through the build and publish section. The
operating system releases it when this process exits, including after SIGKILL,
so a killed builder cannot leave a stale directory lock that blocks every
later build. Older scripts created a directory lock; a leftover one is removed
before the lock file is opened.
"""

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
import time


LOCK_TIMEOUT_SECONDS = 300


def checkout_usable(checkout, patch_id, patch_file):
    try:
        with open(os.path.join(checkout, ".peri-patch-sha256"), encoding="utf-8") as stamp:
            if stamp.read().strip() != patch_id:
                return False
    except OSError:
        return False
    result = subprocess.run(
        ["git", "-C", checkout, "apply", "--check", "--reverse", patch_file],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    return result.returncode == 0


def try_lock(fd):
    if os.name == "nt":
        import msvcrt

        try:
            os.lseek(fd, 0, os.SEEK_SET)
            msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
            return True
        except OSError:
            return False
    import fcntl

    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return True
    except OSError:
        return False


def acquire_lock(lock_path, label):
    if os.path.isdir(lock_path):
        shutil.rmtree(lock_path, ignore_errors=True)
    fd = os.open(lock_path, os.O_RDWR | os.O_CREAT, 0o644)
    try:
        if os.fstat(fd).st_size == 0:
            os.write(fd, b"\0")
        deadline = time.monotonic() + LOCK_TIMEOUT_SECONDS
        while not try_lock(fd):
            if time.monotonic() >= deadline:
                raise TimeoutError(
                    f"timed out waiting for the {label} patch cache lock: {lock_path}"
                )
            time.sleep(0.2)
    except BaseException:
        os.close(fd)
        raise
    return fd


def run_git(*arguments):
    subprocess.run(["git", *arguments], check=True)


def build_staging(cache_dir, repo_url, revision, patch_file, patch_id):
    staging = tempfile.mkdtemp(prefix="staging.", dir=cache_dir)
    try:
        run_git("-C", staging, "init", "-q")
        run_git("-C", staging, "fetch", "-q", "--depth", "1", repo_url, revision)
        run_git("-C", staging, "checkout", "-q", "--detach", "FETCH_HEAD")
        head = subprocess.check_output(
            ["git", "-C", staging, "rev-parse", "HEAD"],
            text=True,
        ).strip()
        if head != revision:
            raise RuntimeError(f"checked out {head}, expected {revision}")
        run_git("-C", staging, "apply", "--check", patch_file)
        run_git("-C", staging, "apply", "--whitespace=error", patch_file)
        with open(
            os.path.join(staging, ".peri-patch-sha256"), "w", encoding="utf-8"
        ) as stamp:
            stamp.write(patch_id + "\n")
        return staging
    except BaseException:
        shutil.rmtree(staging, ignore_errors=True)
        raise


def remove_path(path):
    if os.path.isdir(path) and not os.path.islink(path):
        shutil.rmtree(path, ignore_errors=True)
        return
    try:
        os.remove(path)
    except OSError:
        pass


def publish(staging, checkout):
    # The caller holds the lock and has verified `checkout` is unusable, so
    # moving it aside cannot disturb a live cargo build using that checkout.
    if os.path.lexists(checkout):
        quarantine = os.path.join(
            os.path.dirname(checkout),
            f"quarantine.{os.getpid()}.{time.time_ns()}",
        )
        os.rename(checkout, quarantine)
        remove_path(quarantine)
    os.rename(staging, checkout)


def prepare(args):
    try:
        os.makedirs(args.cache_dir, exist_ok=True)
    except OSError as error:
        print(
            f"error: cannot create the {args.label} patch cache directory: "
            f"{args.cache_dir} ({error})",
            file=sys.stderr,
        )
        return 1
    checkout = os.path.join(args.cache_dir, args.patch_id)
    if checkout_usable(checkout, args.patch_id, args.patch_file):
        return 0
    lock_path = os.path.join(args.cache_dir, "prepare.lock")
    try:
        fd = acquire_lock(lock_path, args.label)
    except (OSError, TimeoutError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    try:
        if checkout_usable(checkout, args.patch_id, args.patch_file):
            return 0
        for attempt in (1, 2):
            staging = None
            try:
                staging = build_staging(
                    args.cache_dir,
                    args.repo_url,
                    args.revision,
                    args.patch_file,
                    args.patch_id,
                )
                publish(staging, checkout)
                staging = None
                if checkout_usable(checkout, args.patch_id, args.patch_file):
                    return 0
                raise RuntimeError("published checkout is not usable")
            except Exception as error:
                if staging is not None:
                    shutil.rmtree(staging, ignore_errors=True)
                if attempt == 2:
                    print(
                        f"error: unable to prepare the {args.label} patch cache: "
                        f"{checkout} ({error})",
                        file=sys.stderr,
                    )
                    return 1
                print(
                    f"error: {args.label} patch cache is invalid after attempt "
                    f"{attempt}: {checkout}",
                    file=sys.stderr,
                )
                remove_path(checkout)
        return 1
    finally:
        os.close(fd)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cache-dir", required=True)
    parser.add_argument("--patch-id", required=True)
    parser.add_argument("--patch-file", required=True)
    parser.add_argument("--repo-url", required=True)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--label", required=True)
    return prepare(parser.parse_args())


if __name__ == "__main__":
    sys.exit(main())
