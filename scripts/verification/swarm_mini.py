#!/usr/bin/env python3
"""Run Mini twice against PGX (PGBoxDB), a real Sandbox and a loopback model.

Run with pgboxdb, peri-swarm, peri-sandbox and node on PATH. The installation
is shared with the caller. State, credentials, provider settings
and workspaces live in a fresh temporary directory. Never uses an external DSN.
"""

import argparse
import base64
from contextlib import contextmanager
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import shlex
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[2]
STUB = ROOT / "peri-swarm/scripts/local_model_stub.mjs"
HOST = "127.0.0.1"
SESSIONS = "/v1/agents/sessions"
WAIT = 90


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def ports():
    # Reserve all of them together. Supervisor preflight still checks each bind.
    with socket.socket() as a, socket.socket() as b, socket.socket() as c, socket.socket() as d:
        for sock in (a, b, c, d):
            sock.bind((HOST, 0))
        return [sock.getsockname()[1] for sock in (a, b, c, d)]


def wait_for(process, predicate, what):
    deadline = time.monotonic() + WAIT
    while process.poll() is None and time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.25)
    raise RuntimeError(f"{what} did not become ready (exit {process.poll()})")


@contextmanager
def response(port, path, headers=None, body=None):
    conn = HTTPConnection(HOST, port, timeout=WAIT)
    try:
        method = "GET" if body is None else "POST"
        data = None if body is None else json.dumps(body)
        conn.request(method, path, body=data, headers=headers or {})
        with conn.getresponse() as result:
            if result.status >= 400:
                error = json.loads(result.read()).get("error", {})
                code = error.get("code") if isinstance(error, dict) else None
                raise RuntimeError(f"{method} {path} failed with HTTP {result.status} ({code})")
            yield result
    finally:
        conn.close()


def get_json(port, path):
    with response(port, path) as result:
        return json.load(result)


class Mini:
    def __init__(self, root):
        self.root = root
        self.data = root / "state"
        self.gateway, self.sandbox, database, self.model = ports()
        # Keep the public supervisor CLI intact. Only rebind its fixed loopback
        # ports in this test process so a developer's normal Mini can stay up.
        self.command = [sys.executable, "-IB", "-c", (
            f"import sys; sys.path.insert(0, {str(ROOT / 'scripts')!r}); import mini; "
            f"mini.GATEWAY, mini.SANDBOX, mini.pg.PORT = {self.gateway}, {self.sandbox}, {database}; "
            "sys.exit(mini.main())"
        )]
        home = root / "home"
        settings = home / ".peri/settings.json"
        settings.parent.mkdir(parents=True)
        self.provider_secret = secrets.token_hex(16)
        self.feedback = secrets.token_hex(16)
        settings.write_text(json.dumps({"config": {
            "active_alias": "sonnet",
            "providers": [{"id": "stub", "type": "openai", "apiKey": self.provider_secret,
                           "baseUrl": f"http://{HOST}:{self.model}/v1"}],
            "profiles": {"sonnet": {"provider": "stub", "model": "stub-model"}},
        }}))
        self.env = {key: os.environ[key] for key in ("PATH", "LANG", "LC_ALL", "SHELL") if key in os.environ}
        self.env["PATH"] = os.pathsep.join(str(Path(entry).absolute()) for entry in os.get_exec_path() if entry)
        self.env.update(HOME=str(home), TMPDIR=str(root), PERI_MINI_DATA=str(self.data),
                        MISE_OFFLINE="1", MISE_AUTO_INSTALL="0", NO_PROXY="localhost,127.0.0.1")
        self.headers = {"Content-Type": "application/json", "OpenAI-Beta": "agents=v1",
                        "x-peri-swarm-expect": "1"}

    def mini(self, *args, timeout=30):
        result = subprocess.run([*self.command, *args], cwd=self.root, env=self.env,
                                timeout=timeout, capture_output=True, text=True)
        require(result.returncode == 0, f"Mini {' '.join(args)} failed: {result.stderr.strip()}")

    @contextmanager
    def provider(self, cron_check=False):
        def ready():
            try:
                return get_json(self.model, "/healthz")["status"] == "ok"
            except OSError:
                return False

        env = dict(self.env, PERI_STUB_PORT=str(self.model), PERI_STUB_CHUNK_DELAY_MS="0",
                   PERI_STUB_COMMANDS=json.dumps({
                       "write": {"tool": "Write", "arguments": {"file_path": "witness.txt", "content": "mini-local"}},
                       "read": {"tool": "Read", "arguments": {"file_path": "witness.txt"},
                                "expectResult": "mini-local"},
                       "copy": "cat witness.txt > copy.txt",
                       "ask": {
                           "tool": "AskUserQuestion",
                           "arguments": {"questions": [
                               {"header": "Plan", "question": "Which plan?",
                                "options": [{"label": "A"}, {"label": "B"}]},
                               {"header": "Tools", "question": "Which tools?", "multiSelect": True,
                                "options": [{"label": "Read"}, {"label": "Write"}]},
                               {"header": "Feedback", "question": "Any notes?",
                                "options": [{"label": "None"}, {"label": "Other"}]},
                           ]},
                           "expectResult": "[问: Plan]\n回答: B\n\n[问: Tools]\n回答: Read, Write"
                                           f"\n\n[问: Feedback]\n回答: {self.feedback}",
                       },
                   }))
        if cron_check:
            env["PERI_STUB_CRON_CHECK"] = "1"
        with (self.root / "provider.log").open("w") as log:
            proc = subprocess.Popen(["node", str(STUB)], env=env, cwd=self.root,
                                    stdout=log, stderr=subprocess.STDOUT)
            try:
                wait_for(proc, ready, "model stub")
                yield
            finally:
                proc.terminate()
                proc.wait(timeout=10)

    @contextmanager
    def up(self):
        def ready():
            state = self.data / "supervisor.json"
            return state.is_file() and json.loads(state.read_text())["phase"] == "ready"

        self.mini("preflight", "--offline")
        with (self.root / "supervisor.log").open("a") as log:
            proc = subprocess.Popen([*self.command, "up", "--offline"], env=self.env,
                                    cwd=self.root, stdout=log, stderr=subprocess.STDOUT)
            try:
                wait_for(proc, ready, "Mini")
                self.mini("status")
                creds = self.data / "env"
                require(creds.stat().st_mode & 0o777 == 0o600, "Expected mode 0600 on Mini credentials")
                auth = dict(line.split("=", 1) for line in shlex.split(creds.read_text()))
                self.headers["Authorization"] = "Bearer " + auth["PERI_SWARM_API_KEY"]
                self.sandbox_headers = {"Authorization": "Bearer " + auth["PERI_SWARM_BUN_TOKEN"]}
                yield
            finally:
                try:
                    if proc.poll() is None:
                        self.mini("down", timeout=140)
                finally:
                    if proc.poll() is None:
                        proc.terminate()
                    require(proc.wait(timeout=100) == 0, "Mini exited with an error. Re-run with --keep to inspect logs")

    def request(self, path, body=None):
        with response(self.gateway, SESSIONS + path, self.headers, body) as result:
            return json.load(result)

    def create(self):
        result = self.request("", {"environment": {"type": "none"}, "agent": {"model": "stub-model"}})
        require(result["environment"] == {"type": "none"} and not result.get("sandbox"),
                "Expected a session without an external workspace")
        return "/" + result["id"]

    def create_hosted(self):
        result = self.request("", {"environment": {"type": "openai_hosted"}, "agent": {"model": "stub-model"}})
        session = "/" + result["id"]
        environment = result["environment"]["id"]
        sandbox = result["sandbox"]["sandboxId"]
        require(environment and sandbox, "Missing hosted binding")
        return session, environment, sandbox

    def sandbox_file(self, sandbox, filename):
        path = f"/v1/sandboxes/{sandbox}/file?path={filename}"
        with response(self.sandbox, path, self.sandbox_headers) as result:
            return result.read()

    def turn(self, session, text, on_action=None):
        key = str(uuid4())
        endpoint = SESSIONS + session + "/events"
        body = {"events": [{"type": "agent.session.input.message", "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]}
        ]}]}
        with response(self.gateway, endpoint, self.headers) as stream:
            with response(self.gateway, endpoint, {**self.headers, "Idempotency-Key": key}, body) as result:
                require(result.status == 202 and json.load(result)["inputId"] == key, "Input was not accepted")
            deadline = time.monotonic() + WAIT
            while time.monotonic() < deadline:
                line = stream.readline()
                if not line:
                    break
                if not line.startswith(b"data:"):
                    continue
                event = json.loads(line[5:])
                kind = event.get("type")
                require("fromSeq" not in event and kind not in (
                    "error", "agent.session.failed", "agent.session.turn.failed",
                    "agent.session.turn.cancelled"), f"Failed SSE turn ({kind})")
                if kind == "agent.session.requires_action":
                    actions = event["session"]["required_actions"]
                    if actions:
                        require(on_action and len(actions) == 1, "Unexpected required action")
                        require(actions[0]["turn_id"] == f"turn_input_{key}", "Action belongs to a different turn")
                        on_action(actions[0])
                if kind == "agent.session.turn.completed" and event["turn"]["id"] == f"turn_input_{key}":
                    require(event["turn"]["status"] == "completed", "Turn did not succeed")
                    return
            raise RuntimeError("No matching completed SSE turn")

    def ask(self, session):
        def answer(action):
            require(action["type"] == "peri_elicitation_request", "Expected an AskUserQuestion form")
            require(self.request(session)["required_actions"] == [action], "SSE and session disagree")
            body = {"events": [{
                "type": "agent.session.input.peri_elicitation_request_result",
                "request_id": action["request_id"],
                "response": {"action": "accept", "content": {
                    "ask_user_question_0": "B",
                    "ask_user_question_1": ["Read", "Write"],
                    "ask_user_question_2": self.feedback,
                }},
            }]}
            with response(self.gateway, SESSIONS + session + "/events", self.headers, body) as result:
                require(result.status == 202 and json.load(result)["decision"] == "accept",
                        "Form submission failed")

        self.turn(session, "[[tool:ask]]", answer)
        turns = get_json(self.model, "/__stats")["turns"]
        require(any(row.get("directive") == "ask" and row.get("resultMatches") for row in turns),
                "The model never received the three submitted answers")
        require(not self.request(session).get("required_actions"), "Question still pending")
        print("PASS AskUserQuestion choices, custom feedback and model continuation", flush=True)

    def answers(self, session):
        rows = self.request(session + "/items?order=asc&limit=100")["data"]
        return [item["content"][0]["text"] for item in rows
                if item.get("role") == "assistant" and item.get("phase") == "final_answer"]


def verify(stack, hosted_worker=False):
    code = secrets.token_hex(16)
    sample = secrets.token_bytes(32)
    with stack.up():
        state = stack.data / "supervisor.json"
        running = state.read_bytes()
        stack.mini("up", "--offline")
        require(state.read_bytes() == running, "A second up replaced the running supervisor")
        saved = [(stack.data / name).read_bytes() for name in ("machine-id", "env", "pgboxdb-password")]
        first, second = stack.create(), stack.create()
        workspace = stack.data / "workspace" / first[1:]
        other = stack.data / "workspace" / second[1:]
        require(workspace.is_dir() and other.is_dir() and workspace != other, "Workspaces are not isolated")
        print("PASS Mini health, probe, idempotent up, two type=none sessions", flush=True)
        stack.turn(first, "[[tool:write]]")
        witness = workspace / "witness.txt"
        require(witness.is_file() and witness.read_text() == "mini-local", "Write did not update the session directory")
        require(not (other / "witness.txt").exists(), "Write affected another session")
        stack.turn(first, f"Remember the verification code {code} for our next turn. Acknowledge receipt.")
        before = stack.answers(first)
        require(before and before[-1] == "stub-code-saved", "First answer not persisted in items")
        print("PASS real workspace write, SSE completion and persisted messages", flush=True)
        hosted, environment, sandbox = stack.create_hosted()
        files = f"/v1/agents/environments/{environment}/files"
        body = {"type": "inline", "path": "/workspace/proof.bin", "data": base64.b64encode(sample).decode()}
        with response(stack.gateway, files, stack.headers, body) as result:
            entry = json.load(result)
        require(entry["environment_id"] == environment and entry["size_bytes"] == len(sample),
                "Upload returned an unexpected environment or size")
        require(stack.sandbox_file(sandbox, "proof.bin") == sample, "Sandbox did not store uploaded bytes")
        if hosted_worker:
            stack.turn(hosted, "[[tool:write]]")
            require(stack.sandbox_file(sandbox, "witness.txt") == b"mini-local", "Hosted Write failed")
    with stack.up():
        require(saved == [(stack.data / name).read_bytes() for name in ("machine-id", "env", "pgboxdb-password")],
                "Machine identity or credentials changed after restart")
        require(stack.answers(first) == before, "Restart changed historical answers")
        stack.turn(first, "What verification code did I give you? Reply with the code only.")
        require(stack.answers(first)[-1] == code, "Agent did not recover conversation history")
        stack.turn(first, "[[tool:read]]")
        stack.turn(first, "[[tool:copy]]")
        copy = workspace / "copy.txt"
        require(copy.is_file() and copy.read_text() == "mini-local", "Bash did not copy the original file")
        require(not (other / "copy.txt").exists(), "Bash affected another session")
        stats = get_json(stack.model, "/__stats")
        calls = [turn["toolName"].split("__")[-1] for turn in stats["turns"] if turn["kind"] == "tool_call"]
        expected = (["Write", "Write"] if hosted_worker else ["Write"]) + ["Read", "Bash"]
        require(calls == expected, f"Unexpected workspace calls: {calls}")
        require(any(row.get("directive") == "read" and row.get("resultMatches") for row in stats["turns"]),
                "Read did not return the original file contents to the model")
        print("PASS down/up, restored session history, credentials and local workspace", flush=True)
        recovered = stack.request(hosted)
        require(recovered["environment"]["id"] == environment and recovered["sandbox"]["sandboxId"] == sandbox,
                "Hosted session lost its binding on restart")
        with response(stack.gateway, files, stack.headers) as result:
            require(entry in json.load(result)["data"], "Hosted file absent after restart")
        require(stack.sandbox_file(sandbox, "proof.bin") == sample, "Hosted file changed on restart")
        print("PASS hosted binding, file upload, listing and byte-for-byte download after restart", flush=True)
        if hosted_worker:
            stack.turn(hosted, "[[tool:read]]")
            stack.turn(hosted, "[[tool:copy]]")
            require(stack.sandbox_file(sandbox, "copy.txt") == b"mini-local", "Hosted Bash failed")
            turns = get_json(stack.model, "/__stats")["turns"][len(stats["turns"]):]
            require(any(row.get("directive") == "read" and row.get("resultMatches") for row in turns),
                    "Hosted Read did not return the file to the model")
            local = stack.data / "workspace" / hosted[1:]
            require(not (local / "copy.txt").exists() and not (local / "witness.txt").exists(),
                    "Hosted tool execution wrote into the gateway workspace")
            print("PASS hosted SRT worker Write, Read and Bash across restart", flush=True)
        stack.ask(stack.create())
    sensitive = [line.split(b"=", 1)[1] for line in saved[1].splitlines()]
    sensitive.extend([saved[2].strip(), stack.provider_secret.encode()])
    for log in [*stack.data.glob("*.log"), stack.root / "supervisor.log"]:
        content = log.read_bytes()
        require(not any(value and value in content for value in sensitive),
                f"Sensitive value appeared in {log.name}")
    print("PASS shutdown and log redaction")


def verify_cron(stack):
    """Exercise the real minute clock without polling the session and keeping it awake."""
    stack.env.update(PERI_SWARM_SESSION_IDLE_SECS="2", PERI_SWARM_STATS_INTERVAL_SECS="1")

    def cron():
        return get_json(stack.model, "/__stats")["cron"]

    def snapshots():
        for line in (stack.data / "gateway.log").read_text(errors="replace").splitlines():
            start = line.find('{"report_version":')
            if start < 0 or "runtime snapshot" not in line:
                continue
            try:
                yield json.JSONDecoder().raw_decode(line[start:])[0]
            except json.JSONDecodeError:
                # The periodic writer may still be appending its latest record.
                continue

    def eventually(predicate, message):
        deadline = time.monotonic() + WAIT
        while time.monotonic() < deadline:
            if predicate():
                return
            time.sleep(0.5)
        raise RuntimeError(message)

    with stack.provider(cron_check=True), stack.up():
        session = stack.create()
        stack.turn(session, "[[tool:schedule]]")
        require(cron()["registered"], "The model did not receive the cron registration receipt")
        # A registration immediately before the minute boundary may fire
        # before idle expiry. Wait for the next real firing in that case.
        eventually(lambda: cron()["triggeredAfterMs"] >= 4000, "No matching post-idle cron trigger")
        require(any(row["scheduling"]["live_hosts"] == 1 and row["close"]["idle_retired_total"] == 0
                    and not row["streams"]["subscribers"] and not row["work"]["active_turns"]
                    for row in snapshots()), "No evidence of an idle resident host")
        print("PASS scheduled user reminder reached the model after idle expiry", flush=True)
        stack.turn(session, "[[tool:unschedule]]")
        require(cron()["removed"], "The registered task was not removed")
        eventually(lambda: any(row["scheduling"]["live_hosts"] == 0
                               and row["close"]["idle_retired_total"] == 1 for row in snapshots()),
                   "The idle host was not retired after cron removal")
        print("PASS idle host retired after cron removal", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--keep", action="store_true", help="retain the private test directory for diagnosis")
    parser.add_argument("--hosted", action="store_true", help="also run hosted workspace tools (requires working SRT)")
    parser.add_argument("--cron", action="store_true", help="also verify the real minute clock and idle retirement")
    args = parser.parse_args()
    os.umask(0o077)
    for binary in ("pgboxdb", "node"):
        require(shutil.which(binary), f"Missing {binary} on PATH")
    root = Path(tempfile.mkdtemp(prefix="mini-verify-")).resolve()
    try:
        stack = Mini(root)
        with stack.provider():
            verify(stack, args.hosted)
        if args.cron:
            verify_cron(Mini(root / "cron"))
    finally:
        if args.keep or any((path / "state/supervisor.json").exists() for path in (root, root / "cron")):
            print(f"Private test directory retained at {root}", file=sys.stderr)
        else:
            shutil.rmtree(root)


if __name__ == "__main__":
    main()
