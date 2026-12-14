"""Process-level tests with temporary homes, real signals and loopback listeners."""

import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest

SCRIPTS = Path(__file__).resolve().parent
TOOLS = r'''
import http.server
import json
import os
from pathlib import Path
import signal
import sys

def record(event):
    with (Path.home() / "events").open("a") as out:
        print(event, file=out, flush=True)

def exit_service(signum, _frame):
    held = Path.home() / "hold"
    if tool == "peri-swarm" and held.exists():
        held.unlink()
        record("gateway drain blocked")
        return
    record(f"{tool} stop {signum}")
    if tool == "pgboxdb":
        state.unlink(missing_ok=True)
    sys.exit(0)

tool = Path(sys.argv[0]).name
args = sys.argv[1:]
env = os.environ
if tool == "bash":
    import shutil
    assert len(args) == 1 and Path(args[0]).name == "install-pgboxdb.sh"
    assert "PGBOXDB_HOME" not in env and "PGBOXDB_PASSWORD" not in env
    record("install pgboxdb")
    prefix = Path.home() / ".local/share/peri-mini/pgboxdb/0.2.0"
    (prefix / "bin").mkdir(parents=True)
    shutil.copytree(Path.home() / "share", prefix / "share")
    shutil.copy2(Path.home() / "bin/postgres", prefix / "bin/postgres")
    shutil.copy2(__file__, prefix / "bin/pgboxdb")
    print(prefix / "bin/pgboxdb")
elif tool == "pgboxdb":
    assert not any(k in env for k in ("PGHOST", "PGBOXDB_RUN_DIR", "PERI_SWARM_API_KEY", "PERI_SWARM_BUN_TOKEN"))
    if args == ["--json", "version"]:
        print(json.dumps({"pgboxdb_version": env.get("VERSION", "0.2.0")}))
        sys.exit(0)
    home = Path(env["PGBOXDB_HOME"])
    assert home == Path.home() / "state/pgboxdb"
    assert env["PGBOXDB_LISTEN"] == "127.0.0.1" and env["PGBOXDB_DURABILITY"] == "full"
    port, password = int(env["PGBOXDB_PORT"]), env["PGBOXDB_PASSWORD"]
    assert password == (home.parent / "pgboxdb-password").read_text().strip()
    assert len(password) == 64 and all(password not in a for a in sys.argv)
    data = home / "data"
    state = data / "postmaster.pid"
    config = home / "config.json"
    if args == ["serve"]:
        record("pgboxdb start")
        print(password, file=sys.stderr, flush=True)
        if env.get("FAILED") == "pgboxdb":
            print("initialization failed", file=sys.stderr)
            sys.exit(4)
        signal.signal(signal.SIGINT, exit_service)
        data.mkdir(parents=True, exist_ok=True)
        if not config.exists():
            config.write_text(json.dumps(dict(port=port, password=password, durability="full",
                                              listen=["127.0.0.1"], run_dir=None)))
        state.write_text(str(os.getpid()))
        signal.pause()
    assert args[0] == "--json"
    if not state.exists():
        sys.exit(3)
    if args[1:] == ["status"]:
        if env.get("TRANSIENT") and not (data / "attempted").exists():
            (data / "attempted").touch()
            sys.exit(1)
        print(json.dumps(dict(home=str(home) if "FOREIGN" not in env else "/foreign", data_dir=str(data),
                              running=True, port=port, durability="full", pid=int(state.read_text()))))
    elif args[1:] == ["ls"]:
        print(json.dumps([dict(name=p.name, status="ready", ttl=env.get("TTL", "unlimited"), expires_at=None)
                          for p in data.glob("peri_*")]))
    else:
        assert len(args) == 3 and args[2] in ("peri_session", "peri_swarm_state")
        name = args[2]
        if args[1] == "create":
            if env.get("FAILED") == name:
                print(password, file=sys.stderr)
                sys.exit(1)
            (data / name).touch(exist_ok=False)
            record("create " + name)
            print(json.dumps(dict(database=name)))
        else:
            assert args[1] == "url" and (data / name).is_file()
            host = env.get("URL_HOST", "127.0.0.1")
            print(json.dumps(dict(database=name, url=f"postgres://postgres:{password}@{host}:{port}/{name}")))
else:
    assert not any(key.startswith("PGBOXDB_") for key in env)
    token = env["PERI_SWARM_BUN_TOKEN"]
    if tool == "peri-sandbox":
        assert args == ["serve"] and "PERI_SWARM_API_KEY" not in env
        assert env["PERI_SANDBOX_PUBLIC_BASE_URL"] == "http://" + env["PERI_SWARM_BUN_BIND"]
        bind = env["PERI_SWARM_BUN_BIND"]
        (Path.home() / "token").write_text(token)
    else:
        assert (Path.home() / "token").read_text() == token
        assert env["PERI_SWARM_STATE_STORE"].endswith("/peri_swarm_state")
        assert env["PERI_SWARM_SESSION_STORE"].endswith("/peri_session")
        assert Path(env["PERI_SWARM_SETTINGS_PATH"]).is_file()
        assert "PERI_SWARM_BIND_ALLOW_NON_LOOPBACK" not in env
        if args[0] == "check-config":
            record("probe" if "--probe" in args else "config")
            sys.exit(2 if env.get("FAILED") in args else 0)
        assert args == ["--mini"]
        bind = env["PERI_SWARM_BIND"]
        print(env["PERI_SWARM_API_KEY"], env["PERI_SWARM_STATE_STORE"], "provider-secret", flush=True)
    print(token, flush=True)
    host, port = bind.split(":")
    assert host == "127.0.0.1"
    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            assert self.path == "/healthz"
            self.send_response(503 if os.getenv("FAILED") == tool else 200)
            self.end_headers()
        def log_message(self, *args): pass
    with http.server.HTTPServer((host, int(port)), Handler) as server:
        signal.signal(signal.SIGINT, exit_service)
        signal.signal(signal.SIGTERM, exit_service)
        record(tool + " start")
        server.serve_forever()
'''


def ports():
    sockets = [socket.socket() for _ in range(3)]
    try:
        for sock in sockets:
            sock.bind(("127.0.0.1", 0))
        return tuple(sock.getsockname()[1] for sock in sockets)
    finally:
        for sock in sockets:
            sock.close()


class MiniTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.root = self.home / "state"
        self.bin = self.home / "bin"
        self.bin.mkdir()
        self.share = self.home / "share/pgboxdb"
        (self.share / "base-cluster/global").mkdir(parents=True)
        (self.share / "base-cluster/global/pg_control").touch()
        (self.share / "dist.json").write_text('{"pgboxdb_version":"0.2.0"}')
        (self.bin / "postgres").touch(mode=0o700)
        for name in ("pgboxdb", "peri-sandbox", "peri-swarm"):
            binary = self.bin / name
            binary.write_text(f"#!{sys.executable}\n" + TOOLS)
            binary.chmod(0o700)
        self.settings = self.home / ".peri/settings.json"
        self.settings.parent.mkdir()
        self.settings.write_text('{"config":{"providers":[{"apiKey":"provider-secret"}]}}')
        self.events = self.home / "events"
        self.home_db = self.root / "pgboxdb"
        self.pid = self.home_db / "data/postmaster.pid"
        self.password = self.root / "pgboxdb-password"
        self.env = dict(PATH=str(self.bin), HOME=str(self.home),
                        PERI_MINI_DATA=str(self.root), PGHOST="wrong", PGBOXDB_HOME="/wrong",
                        PGBOXDB_RUN_DIR="/wrong", PGBOXDB_PASSWORD="wrong", PGBOXDB_DURABILITY="ephemeral",
                        PERI_SWARM_BIND_ALLOW_NON_LOOPBACK="1")
        self.ports = ports()
        # Isolate parallel tests without introducing deployment knobs.
        self.script = self.home / "run.py"
        self.script.write_text(f"""
import sys
sys.path.insert(0, {str(SCRIPTS)!r})
import mini
mini.pg.PORT, mini.SANDBOX, mini.GATEWAY = {self.ports!r}
mini.HTTP_WAIT = 1.5
mini.PG_WAIT = 3
mini.DRAIN["gateway"] = 0.75
try:
    sys.exit(mini.main())
except (mini.MiniError, OSError) as exc:
    sys.exit(str(exc))
""")
        self.cmd = [sys.executable, str(self.script)]

    def cli(self, *args, fail=False):
        result = subprocess.run(self.cmd + list(args), env=self.env, text=True, timeout=18,
                                capture_output=True)
        text = result.stdout + result.stderr
        self.assertEqual(result.returncode != 0, fail, text)
        return text

    def up(self, offline=True):
        command = self.cmd + ["up"] + (["--offline"] if offline else [])
        process = subprocess.Popen(command, env=self.env, text=True,
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.addCleanup(self.cleanup_process, process)
        for _ in range(130):
            if process.poll() is not None:
                self.fail(process.communicate()[0])
            path = self.root / "supervisor.json"
            if path.exists() and json.loads(path.read_text())["phase"] == "ready":
                return process
            time.sleep(0.1)
        self.fail("Mini did not become ready")

    @staticmethod
    def cleanup_process(process):
        if process.poll() is None:
            process.terminate()
        process.communicate(timeout=10)

    def test_full_lifecycle(self):
        self.cli("preflight", "--offline")
        self.assertFalse(self.root.exists())
        process = self.up()
        identity = (self.root / "machine-id").read_text()
        env = (self.root / "env").read_text()
        self.assertEqual((self.root / "env").stat().st_mode & 0o777, 0o600)
        password = self.password.read_text().strip()
        self.assertRegex(password, r"^[a-f0-9]{64}$")
        self.assertEqual(self.password.stat().st_mode & 0o777, 0o600)
        self.assertNotIn(password, (self.root / "supervisor.json").read_text())
        self.assertNotIn(password, (self.root / "pgboxdb.log").read_text())
        self.assertEqual(self.events.read_text().splitlines(),
                         ["pgboxdb start", "create peri_session", "create peri_swarm_state",
                          "peri-sandbox start", "config", "peri-swarm start", "probe"])
        output = self.cli("up") + self.cli("status") + self.cli("logs")
        self.assertEqual(self.events.read_text().count("pgboxdb start"), 1)
        self.assertIn("mini down", self.cli("reset", "--yes", fail=True))
        self.cli("down")
        output += process.communicate(timeout=5)[0]
        self.assertEqual(process.returncode, 0, output)
        for secret in [password, "provider-secret"] + [line.split("=")[1] for line in env.splitlines()]:
            self.assertNotIn(secret, output)
        self.assertEqual(self.events.read_text().splitlines()[-3:],
                         ["peri-swarm stop 2", "peri-sandbox stop 15", "pgboxdb stop 2"])
        process = self.up()
        self.assertEqual((self.root / "machine-id").read_text(), identity)
        self.assertEqual((self.root / "env").read_text(), env)
        self.assertEqual(self.password.read_text().strip(), password)
        self.assertEqual(self.events.read_text().count("create "), 2)
        process.send_signal(signal.SIGINT)
        process.communicate(timeout=10)
        self.assertEqual(process.returncode, 0)
        self.cli("status", fail=True)
        self.cli("reset", fail=True)
        self.assertTrue(self.root.exists())
        self.cli("reset", "--yes")
        self.assertFalse(self.root.exists())

    def test_only_online_up_installs_and_startup_retries_a_transient_socket_error(self):
        (self.bin / "pgboxdb").rename(self.bin / "bash")
        self.env["TRANSIENT"] = "1"
        for args in (("preflight",), ("preflight", "--offline"), ("up", "--offline")):
            self.assertIn("install-pgboxdb.sh", self.cli(*args, fail=True))
        self.assertFalse(self.events.exists())
        process = self.up(offline=False)
        self.assertTrue((self.home_db / "data/attempted").exists())
        self.cli("down")
        process.communicate(timeout=10)
        self.cli("preflight", "--offline")
        self.assertEqual(self.events.read_text().count("install pgboxdb"), 1)

    def test_drain_timeout_retains_dependencies_and_can_retry(self):
        process = self.up()
        (self.home / "hold").touch()
        self.assertIn("Drain timed out", self.cli("down", fail=True))
        self.assertIsNone(process.poll())
        self.assertTrue(self.pid.exists())
        self.assertNotIn("peri-sandbox stop", self.events.read_text())
        self.cli("down")
        process.communicate(timeout=10)
        self.assertFalse(self.pid.exists())

    def test_matching_non_owner_runtime_is_reused_and_left_running(self):
        first = self.up()
        self.cli("down")
        first.communicate(timeout=10)
        self.pid.write_text(str(os.getpid()))
        process = self.up()
        self.cli("down")
        process.communicate(timeout=10)
        self.assertTrue(self.pid.exists())
        self.assertEqual(self.events.read_text().count("pgboxdb start"), 1)
        self.assertIn("PID file", self.cli("reset", "--yes", fail=True))
        self.assertTrue(self.pid.exists())

    def test_failures_unwind_only_owned_processes(self):
        for phase in ("pgboxdb", "peri_swarm_state", "peri-sandbox", "check-config", "--probe"):
            with self.subTest(phase=phase):
                self.env["FAILED"] = phase
                error = self.cli("up", "--offline", fail=True)
                self.assertNotIn(self.password.read_text().strip(), error)
                self.assertFalse(self.pid.exists())
                self.assertFalse((self.root / "supervisor.json").exists())
        self.assertIn("peri-swarm stop 2", self.events.read_text())

    def test_safety_preflight(self):
        self.settings.unlink()
        self.assertIn("settings.example.json", self.cli("up", fail=True))
        self.settings.write_text("{}")
        self.env["PERI_SWARM_STATE_STORE"] = "postgresql://local:private@invalid/db"
        error = self.cli("up", fail=True)
        self.assertIn("Unset PERI_SWARM_STATE_STORE", error)
        self.assertNotIn("private", error)
        del self.env["PERI_SWARM_STATE_STORE"]
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", self.ports[-1]))
            sock.listen()
            self.assertIn("lsof", self.cli("up", fail=True))
        (self.share / "base-cluster/global/pg_control").unlink()
        self.assertIn("complete PGBoxDB", self.cli("up", "--offline", fail=True))
        (self.bin / "pgboxdb").unlink()
        self.assertIn("install-pgboxdb.sh", self.cli("up", "--offline", fail=True))
        self.assertFalse(self.events.exists())
        self.assertFalse((self.root / "env").exists())

    def test_reject_wrong_release_before_inspecting_data(self):
        self.env["VERSION"] = "0.1.3"
        for mode in ((), ("--offline",)):
            error = self.cli("up", *mode, fail=True)
            self.assertIn(str(self.bin / "pgboxdb"), error)
            self.assertIn("0.2.0", error)
        self.assertFalse((self.root / "env").exists())
        self.assertFalse(self.home_db.exists())

    def test_reject_foreign_database(self):
        self.env["FOREIGN"] = "1"
        self.assertIn("unexpected PGBoxDB runtime", self.cli("up", "--offline", fail=True))
        self.assertNotIn("create ", self.events.read_text())

    def test_reject_expiring_databases_and_unexpected_urls(self):
        self.env["TTL"] = "1h"
        self.assertIn("permanent", self.cli("up", "--offline", fail=True))
        del self.env["TTL"]
        self.env["URL_HOST"] = "localhost"
        error = self.cli("up", "--offline", fail=True)
        self.assertIn("unexpected PGBoxDB URL", error)
        self.assertNotIn(self.password.read_text().strip(), error)
        self.assertNotIn("peri-sandbox start", self.events.read_text())

    def test_saved_config_and_password_must_match_before_restart(self):
        process = self.up()
        self.cli("down")
        process.communicate(timeout=10)
        path = self.home_db / "config.json"
        saved = json.loads(path.read_text())
        for key, value in (("listen", ["*"]), ("port", 0), ("password", "wrong"),
                           ("durability", "ephemeral"), ("run_dir", "/untrusted")):
            path.write_text(json.dumps({**saved, key: value}))
            error = self.cli("up", "--offline", fail=True)
            self.assertIn("inconsistent", error)
            self.assertNotIn(saved["password"], error)
        path.write_text(json.dumps(saved))
        self.password.unlink()
        self.assertIn("Restore", self.cli("up", "--offline", fail=True))
        self.assertFalse(self.password.exists())
        self.assertEqual(self.events.read_text().count("pgboxdb start"), 1)

    def test_never_signal_a_pid_from_disk_or_reset_unowned_data(self):
        self.root.mkdir()
        (self.root / "supervisor.json").touch(mode=0o600)
        (self.root / "supervisor.json").write_text(json.dumps({
            "children": {"sandbox": {"pid": os.getpid(), "argv": ["peri-sandbox", "serve"]}},
        }))
        self.assertIn("Unmanaged", self.cli("down", fail=True))
        self.cli("up", fail=True)
        self.cli("reset", "--yes", fail=True)
        self.assertTrue(self.root.exists())

    def test_reset_refuses_unrecognized_files_links_and_live_pg(self):
        self.settings.unlink()
        self.cli("up", fail=True)
        foreign = self.root / "unrelated.txt"
        foreign.write_text("keep this")
        self.assertIn("Unrecognized", self.cli("reset", "--yes", fail=True))
        self.assertEqual(foreign.read_text(), "keep this")
        foreign.unlink()
        (self.root / "pg").mkdir()
        (self.root / "pg/postmaster.pid").touch()
        for args in (("up", "--offline"), ("preflight", "--offline"), ("reset", "--yes")):
            self.assertIn("Legacy database", self.cli(*args, fail=True))
        self.assertTrue((self.root / "pg/postmaster.pid").is_file())
        self.assertFalse(self.home_db.exists())
        (self.root / "pg/postmaster.pid").unlink()
        (self.root / "pg").rmdir()
        (self.root / "env").symlink_to(self.script)
        self.assertIn("symlink", self.cli("reset", "--yes", fail=True))
        self.assertTrue(self.script.is_file())

    def test_preflight_denies_template_and_unsafe_secrets(self):
        self.settings.write_text('{"apiKey":"REPLACE-WITH-PROVIDER-KEY"}')
        self.assertIn("settings.example.json", self.cli("preflight", fail=True))
        self.root.mkdir()
        (self.root / "env").touch()
        (self.root / "env").chmod(0o644)
        self.assertIn("chmod 600", self.cli("up", fail=True))

    def test_secret_conflict_and_invalid_identity(self):
        self.env.update(PERI_SWARM_API_KEY="short")
        self.assertIn("16 bytes", self.cli("up", fail=True))
        self.env.update(PERI_SWARM_API_KEY="x" * 20, PERI_SWARM_BUN_TOKEN="bad token")
        self.assertIn("whitespace", self.cli("up", fail=True))
        self.env.update(PERI_SWARM_BUN_TOKEN="good-token", FAILED="pgboxdb")
        self.cli("up", fail=True)
        self.env.update(PERI_SWARM_BUN_TOKEN="changed")
        self.assertIn("conflicts", self.cli("up", fail=True))
        del self.env["PERI_SWARM_BUN_TOKEN"]
        (self.root / "machine-id").write_text("invalid")
        self.assertIn("UUID", self.cli("up", fail=True))
        self.assertEqual((self.root / "machine-id").read_text(), "invalid")


if __name__ == "__main__":
    unittest.main()
