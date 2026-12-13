"""Install and operate Mini's private PGBoxDB distribution and durable stores."""

import json
import os
from pathlib import Path
import shutil
import subprocess

DEPLOY = Path(__file__).resolve().parents[1] / "deploy/peri-swarm-mini"
HOST = "127.0.0.1"
PORT = 5432
DATABASES = {"PERI_SWARM_SESSION_STORE": "peri_session", "PERI_SWARM_STATE_STORE": "peri_swarm_state"}
VERSION = "0.2.0"
INSTALL = "bash deploy/peri-swarm-mini/install-pgboxdb.sh"
HOME = "pgboxdb"
PASSWORD = "pgboxdb-password"


class MiniError(Exception):
    """An actionable message which is safe to display."""


def run(args, *, timeout=10, **kwargs):
    # URLs and even command diagnostics can contain the database password.
    try:
        return subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True, text=True,
                              errors="replace", timeout=timeout, **kwargs)
    except (subprocess.TimeoutExpired, OSError) as error:
        raise MiniError(f"Cannot run {Path(args[0]).name} ({type(error).__name__})") from None


def clean_environment():
    return {name: value for name, value in os.environ.items()
            if not name.startswith(("PG", "PERI_", "RIVET_"))}


def environment(root, password):
    return dict(clean_environment(), PGBOXDB_HOME=str(root / HOME), PGBOXDB_LISTEN=HOST,
                PGBOXDB_PORT=str(PORT), PGBOXDB_DURABILITY="full", PGBOXDB_PASSWORD=password)


def find_pgboxdb(install=False):
    local = Path.home() / ".local/share/peri-mini/pgboxdb" / VERSION / "bin/pgboxdb"
    binary = Path(shutil.which("pgboxdb") or local).resolve()
    if install and not binary.exists():
        print(f"Installing PGBoxDB {VERSION} with SHA-256 verification…", flush=True)
        result = run(["bash", DEPLOY / "install-pgboxdb.sh"], timeout=600, env=clean_environment())
        if result.returncode:
            raise MiniError(f"PGBoxDB download or verification failed. Check network access and run: {INSTALL}")
    # Check the native release layout before execution. In particular, never
    # run a package-manager shim that could download a runtime in offline mode.
    prefix = binary.parent.parent
    share = prefix / "share/pgboxdb"
    if (not binary.is_file() or not os.access(binary, os.X_OK)
            or not os.access(prefix / "bin/postgres", os.X_OK)
            or not (share / "dist.json").is_file()
            or not (share / "base-cluster/global/pg_control").is_file()):
        raise MiniError(f"Expected the complete PGBoxDB {VERSION} distribution at {binary}. "
                        f"Put its bin directory on PATH or run: {INSTALL}")
    result = run([binary, "--json", "version"], env=clean_environment())
    try:
        info = json.loads(result.stdout)
        if result.returncode or not isinstance(info, dict) or info.get("pgboxdb_version") != VERSION:
            raise ValueError
    except ValueError:
        raise MiniError(f"Cannot run PGBoxDB {VERSION} at {binary}. Check architecture and run: {INSTALL}") from None
    return str(binary)


def check_home(root, password):
    """serve reads saved config on restart and ignores new environment overrides."""
    home = root / HOME
    if len(os.fsencode(home / f"run/.s.PGSQL.{PORT}")) > 103:
        raise MiniError("PGBoxDB Unix socket path exceeds 103 bytes. Choose a shorter PERI_MINI_DATA")
    if not home.exists():
        return
    if (not home.is_dir() or home.stat().st_uid != os.getuid() or home.stat().st_mode & 0o077
            or any(item.is_symlink() for item in home.iterdir())):
        raise MiniError(f"Expected a private PGBoxDB directory owned by you: {home}")
    config = home / "config.json"
    if not config.exists():
        # Initializing over an incomplete cluster can overwrite data.tmp.
        if any(item.name not in ("run", "log") for item in home.iterdir()):
            raise MiniError(f"Incomplete PGBoxDB home. Restore the original {config} before proceeding")
        return
    try:
        mode = config.stat()
        if (not config.is_file() or mode.st_uid != os.getuid() or mode.st_nlink != 1
                or mode.st_mode & 0o077 or not (home / "data").is_dir()):
            raise ValueError
        saved = json.loads(config.read_text())
        if (not isinstance(saved, dict) or saved.get("port") != PORT or saved.get("listen") != [HOST]
                or saved.get("durability") != "full" or saved.get("run_dir") is not None
                or not password or saved.get("password") != password):
            raise ValueError
    except (ValueError, OSError):
        raise MiniError(f"Refusing inconsistent PGBoxDB configuration. Restore {config} and {root / PASSWORD}, "
                        f"with full durability and listen address {HOST}:{PORT}") from None


def command(binary, env, *args, not_ready=()):
    result = run([binary, "--json", *args], env=env, timeout=5 if args[0] == "status" else 30)
    if result.returncode in not_ready:
        return None
    try:
        data = json.loads(result.stdout)
        if result.returncode or data is None:
            raise ValueError
        return data
    except ValueError:
        raise MiniError(f"PGBoxDB {args[0]} failed. Inspect pgboxdb.log and the private PGBOXDB_HOME") from None


def running(binary, env, pid=None, *, starting=False):
    home = Path(env["PGBOXDB_HOME"])
    # A postmaster.pid can already exist while the startup socket still refuses
    # connections (exit 1). Only retry that error for our own foreground child.
    status = command(binary, env, "status", not_ready=(1, 3) if starting else (3,))
    if status is None:
        return False
    if (not isinstance(status, dict) or status.get("running") is not True
            or status.get("home") != str(home) or status.get("data_dir") != str(home / "data")
            or status.get("port") != PORT or status.get("durability") != "full"
            or not isinstance(status.get("pid"), int) or status["pid"] <= 0
            or (pid is not None and status["pid"] != pid)):
        raise MiniError(f"Refusing an unexpected PGBoxDB runtime. Check {home} and port {PORT}")
    return True


def provision(binary, env):
    def catalog():
        rows = command(binary, env, "ls")
        if not isinstance(rows, list) or any(not isinstance(row, dict) or not isinstance(row.get("name"), str)
                                             for row in rows):
            raise MiniError("Invalid PGBoxDB database listing")
        present = set()
        for row in rows:
            name = row["name"]
            if name not in DATABASES.values():
                continue
            if row.get("status") != "ready" or row.get("ttl") != "unlimited" or row.get("expires_at") is not None:
                raise MiniError(f"PGBoxDB database {name} is not ready and permanent. Check pgboxdb ls")
            present.add(name)
        return present

    present = catalog()
    for database in DATABASES.values():
        if database not in present:
            command(binary, env, "create", database)
    if len(present) < len(DATABASES) and catalog() != set(DATABASES.values()):
        raise MiniError("PGBoxDB did not create both permanent Mini databases")
    stores = {}
    for key, name in DATABASES.items():
        result = command(binary, env, "url", name)
        # The generated password is hex. Match the complete URL including the
        # database name; never accept alternate hosts, options or credentials.
        expected = f"postgres://postgres:{env['PGBOXDB_PASSWORD']}@{HOST}:{PORT}/{name}"
        if not isinstance(result, dict) or result.get("database") != name or result.get("url") != expected:
            raise MiniError(f"Refusing unexpected PGBoxDB URL for {HOST}:{PORT}/{name}")
        stores[key] = result["url"]
    return stores
