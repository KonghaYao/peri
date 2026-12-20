"""Foreground, single-operator supervisor for the loopback Swarm Mini stack."""

import argparse
from collections import deque
from contextlib import contextmanager
import fcntl
from http.client import HTTPConnection, HTTPException
import json
import os
from pathlib import Path
import re
import secrets
import shlex
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tempfile
from threading import Thread
import time
from uuid import UUID, uuid4

import mini_pg as pg
from mini_pg import MiniError

ROOT = Path(__file__).resolve().parents[1]
GATEWAY, SANDBOX = 8080, 8081
PG_WAIT, HTTP_WAIT = 60, 60
DRAIN = {"gateway": 60, "sandbox": 15, "pgboxdb": 15}
KEY, TOKEN = "PERI_SWARM_API_KEY", "PERI_SWARM_BUN_TOKEN"
EXTERNAL, BINDING = "PERI_MINI_SANDBOX_URL", "sandbox-url"
MARKER = ".peri-mini"
RUNTIME = "supervisor.json"
LOGS = ("pgboxdb", "sandbox", "gateway")
PRIVATE = {RUNTIME, "env", "stop", MARKER, BINDING, pg.PASSWORD,
           *(name + ".log" for name in LOGS)}
MANAGED = PRIVATE | {"machine-id", pg.HOME, "workspace", "sandboxes", "artifacts"}
HINTS = {
    "pgboxdb": "Check pgboxdb.log, the PGBoxDB distribution and local Unix socket permissions",
    "sandbox": "See sandbox.log and run peri-sandbox doctor to check SRT dependencies",
    "gateway": "See gateway.log for provider, migration or state store lock failures",
}


def emit(message):
    print(message, flush=True)


def atomic(path, content):
    """Create a complete mode-0600 file in the destination directory."""
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as out:
        try:
            out.write(content)
            out.flush()
            os.fsync(out.fileno())
            os.replace(out.name, path)
        finally:
            Path(out.name).unlink(missing_ok=True)


def state_dir():
    value = os.environ.get("PERI_MINI_DATA", str(Path.home() / ".local/state/peri-mini"))
    path = Path(value).expanduser()
    if not path.is_absolute() or path.is_symlink() or ".." in path.parts:
        raise MiniError("PERI_MINI_DATA must be an absolute, dedicated directory, not a symlink")
    path = path.resolve()
    if path in (Path("/"), Path.home().resolve(), ROOT) or path in ROOT.parents or path in Path.home().resolve().parents:
        raise MiniError("Choose a dedicated PERI_MINI_DATA directory")
    if path.exists():
        if not path.is_dir() or path.stat().st_uid != os.getuid() or path.stat().st_mode & 0o022:
            raise MiniError(f"{path} must be a directory owned by you with no group or other write access")
        for item in path.iterdir():
            if item.name == "pg" or item.name.startswith("pg."):
                raise MiniError(f"Legacy database state found in {path}. Keep it intact and choose a new PERI_MINI_DATA")
            if item.is_symlink():
                raise MiniError(f"Unexpected symlink in Mini data: {item}")
            if item.name == "artifacts":
                info = item.lstat()
                if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
                    raise MiniError(f"Protect Mini artifact storage with chmod 700 {item}")
                staging = item / ".staging"
                if staging.exists() or staging.is_symlink():
                    staging_info = staging.lstat()
                    if not stat.S_ISDIR(staging_info.st_mode) or staging_info.st_uid != os.getuid() or staging_info.st_mode & 0o077:
                        raise MiniError(f"Protect Mini artifact staging with chmod 700 {staging}")
            if item.name in PRIVATE or item.name == "machine-id":
                info = item.lstat()
                if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_uid != os.getuid():
                    raise MiniError(f"Expected a private regular file: {item}")
                if item.name in PRIVATE and info.st_mode & 0o077:
                    raise MiniError(f"Protect Mini state with chmod 600 {item}")
    return path


@contextmanager
def ownership(root):
    # The supervisor holds the data directory lock for its entire lifetime.
    # Status does not create a lock file, and down never signals a PID from disk.
    fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            yield False
        else:
            if not os.path.samestat(os.fstat(fd), root.stat()):
                raise MiniError("The Mini data directory changed. Retry the command")
            yield True
    finally:
        os.close(fd)


def identity(root, create):
    path = root / "machine-id"
    if not path.exists():
        if not create:
            return None
        atomic(path, f"{uuid4()}\n")
    machine_id = path.read_text().strip()
    try:
        if str(UUID(machine_id)) != machine_id.lower():
            raise ValueError
    except ValueError:
        raise MiniError(f"Invalid machine UUID. Restore the original {path}") from None
    return machine_id


def credentials(root, create):
    path = root / "env"
    saved = {}
    if path.exists():
        mode = path.stat()
        if (not stat.S_ISREG(mode.st_mode) or mode.st_uid != os.getuid()
                or stat.S_IMODE(mode.st_mode) != 0o600 or mode.st_nlink != 1):
            raise MiniError(f"Use a private file owned by you: chmod 600 {path}")
        # Never source this file or evaluate shell expressions.
        try:
            for line in path.read_text().splitlines():
                name, separator, raw = line.partition("=")
                if not separator or name not in (KEY, TOKEN) or name in saved:
                    raise ValueError
                saved[name], = shlex.split(raw)
            if saved.keys() != {KEY, TOKEN}:
                raise ValueError
        except ValueError:
            raise MiniError(f"Invalid credentials file. Restore {path}") from None
    for name in (KEY, TOKEN):
        supplied = os.environ.get(name)
        if name in saved and supplied is not None and supplied != saved[name]:
            raise MiniError(f"{name} conflicts with {path}. Unset it or rotate the file while Mini is stopped")
        if name not in saved:
            if supplied is None and not create:
                continue
            saved[name] = secrets.token_hex(32) if supplied is None else supplied
        value = saved[name]
        if not value or not value.isascii() or not value.isprintable() or any(c.isspace() for c in value):
            raise MiniError(f"{name} must be a non-empty HTTP bearer without whitespace")
        if name == KEY and len(value) < 16:
            raise MiniError(f"{KEY} must be at least 16 bytes. Rotate the gateway key before starting Mini")
    if KEY in saved and saved[KEY] == saved.get(TOKEN):
        raise MiniError(f"Use different values for {KEY} and {TOKEN}")
    if create and not path.exists():
        atomic(path, "".join(f"{k}={shlex.quote(v)}\n" for k, v in saved.items()))
    return saved


def database_password(root, create=False):
    path = root / pg.PASSWORD
    if path.is_file():
        password = path.read_text().strip()
        if not re.fullmatch(r"[a-f0-9]{64}", password):
            raise MiniError(f"Invalid PGBoxDB password file. Restore the original {path}")
        return password
    if (root / pg.HOME).exists() and any((root / pg.HOME).iterdir()):
        raise MiniError(f"PGBoxDB home already exists. Restore the original {path} before proceeding")
    if create:
        password = secrets.token_hex(32)
        atomic(path, password + "\n")
        return password
    return None


def binary(name):
    path = Path(shutil.which(name) or ROOT / "target/release" / name)
    if not path.is_file() or not os.access(path, os.X_OK):
        raise MiniError(f"Install {name} on PATH or build target/release/{name}. See deploy/peri-swarm-mini/README.md")
    return str(path.absolute())


def check_port(port):
    with socket.socket() as sock:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            sock.bind((pg.HOST, port))
            sock.listen()
        except OSError:
            raise MiniError(f"Cannot bind {pg.HOST}:{port}. Inspect lsof -nP -iTCP:{port} -sTCP:LISTEN") from None


def healthy(port):
    conn = HTTPConnection(pg.HOST, port, timeout=1)
    try:
        conn.request("GET", "/healthz")
        return conn.getresponse().status == 200
    except (HTTPException, OSError):
        return False
    finally:
        conn.close()


def external_sandbox(root):
    """A persisted session store must never silently use a different Sandbox."""
    requested = os.environ.get(EXTERNAL)
    path = root / BINDING
    managed = (root / "sandboxes").exists()
    if path.exists():
        try:
            saved, = path.read_text().splitlines()
        except ValueError:
            raise MiniError(f"Restore the original {path}") from None
        if managed or (requested is not None and requested != saved):
            raise MiniError(f"{EXTERNAL} conflicts with {path}. Use a separate PERI_MINI_DATA")
        requested = saved
    elif requested is not None and managed:
        raise MiniError(f"Managed Sandbox data found. Use a separate PERI_MINI_DATA for {EXTERNAL}")
    elif not managed and any((root / name).exists() for name in ("machine-id", "workspace", pg.HOME, pg.PASSWORD)):
        # Managed Mini has always created sandboxes/ before either database.
        raise MiniError(f"Missing Sandbox binding. Restore {path} or choose a new PERI_MINI_DATA")
    if requested is None:
        return None
    match = re.fullmatch(r"http://127\.0\.0\.1:([1-9][0-9]{0,4})", requested)
    if not match or int(match[1]) > 65535 or int(match[1]) in (GATEWAY, pg.PORT):
        raise MiniError(f"{EXTERNAL} must be http://127.0.0.1:<port> on a dedicated port")
    return requested


def check_external(base, auth):
    if TOKEN not in auth:
        raise MiniError(f"Set {TOKEN} to the external Sandbox bearer before first use")
    port = int(base.rsplit(":", 1)[1])

    def probe(route, status, code=None, *, authenticated=False):
        conn = HTTPConnection(pg.HOST, port, timeout=2)
        try:
            headers = {"Authorization": "Bearer " + auth[TOKEN]} if authenticated else {}
            conn.request("GET", route, headers=headers)
            response = conn.getresponse()
            expected = "application/problem+json" if code else "application/json"
            if response.status != status or response.headers.get_content_type() != expected:
                raise ValueError
            body = response.read(4097)
            if len(body) > 4096:
                raise ValueError
            data = json.loads(body)
            if not isinstance(data, dict) or data.get("status") != (status if code else "ok"):
                raise ValueError
            if code and data.get("type") != "urn:peri:sandbox:problem:" + code:
                raise ValueError
        except (HTTPException, OSError, ValueError, RecursionError):
            raise MiniError(f"External Sandbox probe failed. Check {EXTERNAL}, Sandbox v1 and {TOKEN}") from None
        finally:
            conn.close()

    # /healthz is public. Verify the protected route rejects anonymous access
    # before sending the bearer, then check the v1 Problem for an unused ID.
    probe("/healthz", 200)
    path = "/v1/sandboxes/sbx_" + secrets.token_hex(16)
    probe(path, 401, "unauthorized")
    probe(path, 404, "sandbox-not-found", authenticated=True)


def read_settings(path):
    try:
        text = path.read_text() if path.is_file() else ""
        settings = json.loads(text)
        if not isinstance(settings, dict) or "REPLACE-WITH-" in text:
            raise ValueError
        return settings
    except (OSError, ValueError):
        raise MiniError(f"Provide completed settings in {path}. See deploy/peri-swarm-mini/config/settings.example.json") from None


def preflight(root):
    settings = Path.home() / ".peri/settings.json"
    read_settings(settings)
    auth = credentials(root, False)
    identity(root, False)
    password = database_password(root)
    pg.check_home(root, password)
    swarm = binary("peri-swarm")
    external = external_sandbox(root)
    if external:
        check_external(external, auth)
        sandbox = None
    else:
        sandbox = binary("peri-sandbox")
        check_port(SANDBOX)
    check_port(GATEWAY)
    database = pg.find_pgboxdb()
    if not password or not pg.running(database, pg.environment(root, password)):
        check_port(pg.PORT)
    return settings, swarm, sandbox, database, external


def runtime(root):
    try:
        state = json.loads((root / RUNTIME).read_text())
        if not isinstance(state, dict) or not isinstance(state.get("children"), dict):
            raise ValueError
        for name, child in state["children"].items():
            if name not in LOGS or not isinstance(child, dict) or not isinstance(child.get("pid"), int):
                raise ValueError
            if not 0 < child["pid"] < 2 ** 31 or not isinstance(child.get("argv"), list):
                raise ValueError
        return state
    except FileNotFoundError:
        return {}
    except ValueError:
        raise MiniError(f"Invalid {root / RUNTIME}. Inspect the supervisor and children before recovery") from None


def alive(pid):
    if not isinstance(pid, int) or not 0 < pid < 2 ** 31:
        return False
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def ensure_stopped(root):
    state = runtime(root)
    if alive(state.get("pid")):
        raise MiniError("A recorded Mini supervisor may still be running. Inspect supervisor.json")
    for name, child in state.get("children", {}).items():
        if alive(child["pid"]):
            raise MiniError(f"Unmanaged {name} PID {child['pid']} may remain. Inspect it manually before proceeding")


def status(root, active):
    state = runtime(root)
    info = state.get("children", {})
    external = external_sandbox(root)
    ready = active and state.get("phase") == "ready" and state.get("externalSandbox") == external
    try:
        password = database_password(root)
        pg.check_home(root, password)
        pid = info.get("pgboxdb", {}).get("pid")
        running = bool(password) and pg.running(pg.find_pgboxdb(), pg.environment(root, password), pid)
    except MiniError:
        running = False
    emit(f"pgboxdb: {'running' if running else 'unavailable'} on {pg.HOST}:{pg.PORT}")
    for name, port in (("sandbox", SANDBOX), ("gateway", GATEWAY)):
        if name == "sandbox" and external:
            try:
                if ready:
                    check_external(external, credentials(root, False))
            except MiniError:
                ready = False
            emit(f"sandbox (external): {'healthy' if ready else 'unavailable'} at {external}")
            continue
        child = info.get(name, {})
        ok = active and alive(child.get("pid")) and healthy(port)
        emit(f"{name}: {'healthy' if ok else 'unavailable'} at http://{pg.HOST}:{port}")
        ready = ready and ok
    return ready and running


def down(root):
    with ownership(root) as free:
        if free:
            ensure_stopped(root)
            emit("No Mini supervisor is running")
            return
        state = runtime(root)
        if not state.get("run"):
            raise MiniError("Mini is changing state. Retry mini down")
        # Only the owner of this random run identity handles the stop request.
        atomic(root / "stop", state["run"])
    deadline = time.monotonic() + sum(DRAIN.values()) + 40
    while time.monotonic() < deadline:
        with ownership(root) as free:
            if free:
                ensure_stopped(root)
                emit("Mini stopped. Data retained")
                return
        current = runtime(root)
        if current.get("phase") == "blocked" and not (root / "stop").exists():
            raise MiniError("Drain timed out. Dependencies retained. Inspect mini logs and retry mini down")
        if current.get("run") not in (state["run"], None):
            raise MiniError("The Mini supervisor changed. No further stop request was sent")
        time.sleep(0.2)
    raise MiniError("Drain timed out. Data retained. Check mini status and mini logs before retrying")


def reset(root):
    with ownership(root) as free:
        if not free:
            raise MiniError("Stop Mini with mini down before reset")
        ensure_stopped(root)
        marker = root / MARKER
        if not marker.is_file() or marker.read_text().strip() != str(root):
            raise MiniError(f"Refusing to reset a directory not created by Mini: {root}")
        if any(item.name not in MANAGED or item.is_mount() for item in root.iterdir()):
            raise MiniError(f"Unrecognized files or mounted directories in {root}. Move them before resetting Mini")
        if (root / BINDING).exists() and (root / "sandboxes").exists():
            raise MiniError("Refusing to reset a directory with both external and managed Sandbox data")
        home = root / pg.HOME
        if (home / "data/postmaster.pid").exists():
            raise MiniError("A PGBoxDB PID file remains. Verify the database is stopped before resetting")
        pg.check_home(root, database_password(root))
        # Rename while holding the lock so a new supervisor can never start
        # against a partially removed directory.
        removed = root.with_name(f".{root.name}.reset-{uuid4()}")
        root.rename(removed)
        shutil.rmtree(removed)
        emit(f"Removed Mini data in {root}")


def redact(line, sensitive):
    line = re.sub(r"postgres(?:ql)?://\S+", "[database URL]", line)
    for value in sensitive:
        if value:
            line = line.replace(value, "[redacted]")
    return line


def settings_secrets(node):
    if isinstance(node, dict):
        for key, value in node.items():
            if isinstance(value, str) and re.search(r"key|token|password|secret|authorization", key, re.I):
                yield value
            else:
                yield from settings_secrets(value)
    elif isinstance(node, list):
        for item in node:
            yield from settings_secrets(item)


def append_log(path, source, sensitive):
    with source, path.open("a") as out:
        for line in source:
            out.write(redact(line, sensitive))
            out.flush()


class Supervisor:
    def __init__(self, root):
        self.root = root
        self.state = {"run": str(uuid4()), "pid": os.getpid(), "children": {}, "phase": "starting"}
        self.children = {}
        self.readers = {}
        self.stopping = False
        self.sensitive = []

    def publish(self):
        atomic(self.root / RUNTIME, json.dumps(self.state) + "\n")

    def spawn(self, name, command, env):
        child = subprocess.Popen(command, env=env, start_new_session=True, stdin=subprocess.DEVNULL,
                                 stdout=subprocess.DEVNULL if name == "pgboxdb" else subprocess.PIPE,
                                 stderr=subprocess.PIPE if name == "pgboxdb" else subprocess.STDOUT,
                                 text=True, errors="replace")
        self.children[name] = child
        self.state["children"][name] = {"pid": child.pid, "argv": command}
        self.publish()
        reader = Thread(target=append_log, daemon=True,
                        args=(self.root / (name + ".log"), child.stderr or child.stdout, self.sensitive))
        reader.start()
        self.readers[name] = reader

    def request_stop(self, *_):
        self.stopping = True

    def check(self):
        stop = self.root / "stop"
        if self.stopping or (stop.exists() and stop.read_text() == self.state["run"]):
            raise InterruptedError
        for name, child in self.children.items():
            if child.poll() is not None:
                self.readers[name].join(timeout=1)
                message = f"{name} exited ({child.returncode}). {HINTS[name]}"
                if name == "gateway":
                    with (self.root / "gateway.log").open(errors="replace") as log:
                        message += "\n" + "".join(deque(log, maxlen=5))
                raise MiniError(message)

    def wait(self, name, timeout, predicate):
        start = time.monotonic()
        progress = start + 10
        while True:
            self.check()
            if predicate():
                return
            now = time.monotonic()
            if now - start > timeout:
                raise MiniError(f"{name} did not become ready in {timeout}s. {HINTS[name]}")
            if now >= progress:
                emit(f"Waiting for {name} ({int(now - start)}s). See {self.root / (name + '.log')}")
                progress = now + 10
            time.sleep(0.3)

    def check_config(self, swarm, env, probe=False):
        self.check()
        command = [swarm, "check-config", "--mini"]
        if probe:
            command.append("--probe")
        result = pg.run(command, env=env, timeout=30)
        if result.returncode:
            report = redact(result.stdout + result.stderr, self.sensitive)
            raise MiniError(f"{' '.join(command)} failed. Check settings and both stores.\n{report}")

    def run(self):
        signal.signal(signal.SIGINT, self.request_stop)
        signal.signal(signal.SIGTERM, self.request_stop)
        signal.signal(signal.SIGHUP, self.request_stop)
        self.publish()
        try:
            self.start()
            while True:
                self.check()
                time.sleep(0.3)
        except InterruptedError:
            emit("Draining Mini…")
        finally:
            self.stop()

    def start(self):
        root = self.root
        settings, swarm, sandbox, database, external = preflight(root)
        if external:
            if not (root / BINDING).exists():
                atomic(root / BINDING, external + "\n")
            self.state["externalSandbox"] = external
        else:
            (root / "sandboxes").mkdir(exist_ok=True)
        (root / "workspace").mkdir(exist_ok=True)
        artifacts = root / "artifacts"
        staging = artifacts / ".staging"
        for directory in (artifacts, staging):
            directory.mkdir(mode=0o700, exist_ok=True)
            directory.chmod(0o700)
        auth = credentials(root, True)
        machine = identity(root, True)
        self.sensitive.extend(auth.values())
        self.sensitive.extend(settings_secrets(read_settings(settings)))
        self.sensitive.extend(v for k, v in os.environ.items() if k.endswith(("_TOKEN", "_KEY", "_PASSWORD")))
        self.check()
        password = database_password(root, create=True)
        self.sensitive.append(password)
        env = pg.environment(root, password)
        if not pg.running(database, env):
            emit(f"Starting PGBoxDB {pg.VERSION} on {pg.HOST}:{pg.PORT} with full durability")
            self.spawn("pgboxdb", [database, "serve"], env)
            pid = self.children["pgboxdb"].pid
            self.wait("pgboxdb", PG_WAIT, lambda: pg.running(database, env, pid, starting=True))
        else:
            emit("Reusing the existing PGBoxDB runtime. It will remain running after mini down")
        pg.check_home(root, password)
        stores = pg.provision(database, env)
        self.check()
        base = external or f"http://{pg.HOST}:{SANDBOX}"
        if not external:
            sandbox_env = {k: v for k, v in os.environ.items()
                           if not k.startswith(("PERI_SWARM_", "PERI_WEB_", "PERI_ARTIFACTS_", "PGBOXDB_"))}
            sandbox_env.update(PERI_SWARM_BUN_BIND=f"{pg.HOST}:{SANDBOX}", PERI_SANDBOX_PUBLIC_BASE_URL=base,
                               PERI_SWARM_SANDBOXES_ROOT=str(root / "sandboxes"), PERI_SWARM_BUN_TOKEN=auth[TOKEN],
                               PERI_SWARM_IDLE_MS=os.getenv("PERI_SWARM_IDLE_MS", "1800000"))
            self.spawn("sandbox", [sandbox, "serve"], sandbox_env)
            self.wait("sandbox", HTTP_WAIT, lambda: healthy(SANDBOX))
        gateway = {k: v for k, v in os.environ.items()
                   if not k.startswith(("PGBOXDB_", "PERI_SWARM_ARTIFACT_")) and k not in (
                       EXTERNAL, "PERI_SWARM_SANDBOX_BEARER_ENV", "PERI_SWARM_BIND_ALLOW_NON_LOOPBACK",
                       "PERI_SWARM_SANDBOX_ALLOW_NON_LOOPBACK", "PERI_SWARM_SETTINGS_JSON")}
        gateway.update(auth)
        gateway.update(stores)
        gateway.update(PERI_SWARM_BIND=f"{pg.HOST}:{GATEWAY}", PERI_SWARM_MACHINE_ID=machine,
                       PERI_SWARM_SANDBOX_BASE_URL=base, PERI_SWARM_SETTINGS_PATH=str(settings),
                       PERI_SWARM_WORKSPACE_ROOT=str(root / "workspace"),
                       PERI_SWARM_ARTIFACT_BACKEND="fs",
                       PERI_SWARM_ARTIFACT_ROOT=str(root / "artifacts"),
                       PERI_SWARM_ARTIFACT_STAGING_DIR=str(root / "artifacts" / ".staging"))
        self.check_config(swarm, gateway)
        self.spawn("gateway", [swarm, "--mini"], gateway)
        self.wait("gateway", HTTP_WAIT, lambda: healthy(GATEWAY))
        self.check_config(swarm, gateway, probe=True)
        if external:
            check_external(external, auth)
        self.check()
        self.state["phase"] = "ready"
        self.publish()
        emit(f"Mini ready at http://{pg.HOST}:{GATEWAY}. Sandbox {base}. Credentials in {root / 'env'}")
        emit("Trusted local operator only. The gateway can run host commands. Press Ctrl-C to drain")

    def stop(self):
        self.state["phase"] = "draining"
        self.publish()
        for name, timeout in DRAIN.items():
            child = self.children.get(name)
            if child is None:
                continue
            while child.poll() is None:
                child.send_signal(signal.SIGTERM if name == "sandbox" else signal.SIGINT)
                try:
                    child.wait(timeout=timeout)
                except subprocess.TimeoutExpired:
                    # Retain ownership and keep the databases alive until the
                    # gateway drains. A second down may retry the signal.
                    stop = self.root / "stop"
                    stop.unlink(missing_ok=True)
                    self.stopping = False
                    self.state["phase"] = "blocked"
                    self.publish()
                    emit(f"{name} did not stop in {timeout}s. Data retained. Inspect mini logs and retry mini down")
                    while child.poll() is None and not self.stopping:
                        if stop.exists() and stop.read_text() == self.state["run"]:
                            break
                        time.sleep(0.2)
                    self.state["phase"] = "draining"
                    self.publish()
            self.readers[name].join(timeout=1)
            del self.state["children"][name]
            self.publish()
        (self.root / "stop").unlink(missing_ok=True)
        (self.root / RUNTIME).unlink(missing_ok=True)


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__, prog="mise run mini", allow_abbrev=False)
    actions = parser.add_subparsers(dest="action", required=True)
    for action in ("up", "preflight", "status", "down", "logs", "reset"):
        sub = actions.add_parser(action, allow_abbrev=False)
        if action in ("up", "preflight"):
            sub.add_argument("--offline", action="store_true",
                             help="Compatibility flag only. Mini never downloads PGBoxDB at runtime")
        if action == "reset":
            sub.add_argument("--yes", action="store_true", required=True, help="delete the entire Mini state directory")
    args = parser.parse_args()
    root = state_dir()
    if args.action in ("up", "preflight"):
        for name in pg.DATABASES:
            if name in os.environ:
                raise MiniError(f"Unset {name}. Mini provisions its own PGBoxDB databases")
    if args.action == "preflight":
        preflight(root)
        emit("Mini preflight passed")
        return 0
    if args.action == "up":
        root.mkdir(parents=True, exist_ok=True)
        with ownership(root) as free:
            if not free:
                credentials(root, False)
                if status(root, True):
                    return 0
                raise MiniError("Another Mini supervisor is starting, draining or unhealthy. See mini logs")
            ensure_stopped(root)
            if not any(root.iterdir()):
                atomic(root / MARKER, str(root) + "\n")
            Supervisor(root).run()
    elif not root.exists():
        emit("No Mini data directory")
        return 1 if args.action == "status" else 0
    elif args.action == "status":
        with ownership(root) as free:
            return 0 if status(root, not free) else 1
    elif args.action == "down":
        down(root)
    elif args.action == "reset":
        reset(root)
    elif args.action == "logs":
        # Redact restored logs as well. Never source the env file.
        sensitive = list(credentials(root, False).values())
        sensitive.append(database_password(root))
        settings = Path.home() / ".peri/settings.json"
        if settings.is_file():
            sensitive.extend(settings_secrets(read_settings(settings)))
        for name in LOGS:
            path = root / (name + ".log")
            if path.is_file():
                emit(f"--- {path} ---")
                with path.open(errors="replace") as stream:
                    for line in deque(stream, maxlen=100):
                        print(redact(line, sensitive), end="")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (MiniError, OSError) as error:
        sys.exit(f"mini: {error}")
