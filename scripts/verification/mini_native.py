#!/usr/bin/env python3
"""Verify a mise-installed Mini gateway with the independent Sandbox release.

Run mise install --locked in the runtime and sandbox directories before testing.
The release launchers use their normal loopback ports (5432, 8080 and 8081).
All settings, state, credentials and workspaces are temporary.
"""

import argparse
import base64
from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile

from swarm_mini import HOST, ROOT, Mini, get_json, require, response, wait_for


def installed(directory, expected):
    """Only pick the executables under the tools selected by this role's lock."""
    def mise(*args):
        return subprocess.check_output(["mise", *args], cwd=directory, text=True, timeout=30,
                                       env=dict(os.environ, MISE_OFFLINE="1", MISE_AUTO_INSTALL="0")).strip()

    path = json.loads(mise("env", "--json"))["PATH"]
    programs = {}
    for tool, name in expected.items():
        binary = Path(mise("which", name)).resolve()
        root = Path(mise("where", tool)).resolve()
        require(binary.is_relative_to(root) and binary.is_file() and os.access(binary, os.X_OK),
                f"Expected mise-managed {name}")
        require(Path(shutil.which(name, path=path) or ".").resolve() == binary, f"PATH mismatch for {name}")
        programs[name] = str(binary)
    return path, programs


@contextmanager
def sandbox_service(stack, launcher, path, url, token):
    def ready():
        try:
            return get_json(stack.sandbox, "/healthz")["status"] == "ok"
        except OSError:
            return False

    # Reject an occupied port before sending anything to an unrelated service.
    with socket.create_server((HOST, stack.sandbox)):
        pass
    env = dict(stack.env, PATH=path, PERI_SWARM_BUN_BIND=f"{HOST}:{stack.sandbox}",
               PERI_SWARM_BUN_TOKEN=token, PERI_SANDBOX_PUBLIC_BASE_URL=url,
               PERI_SWARM_SANDBOXES_ROOT=str(stack.root / "sandboxes"),
               PERI_SANDBOX_PROVIDER="process-group")
    # Doctor checks an existing 0700 root without creating one itself.
    (stack.root / "sandboxes").mkdir(mode=0o700)
    with (stack.root / "sandbox.log").open("w") as log:
        subprocess.run([launcher, "doctor"], cwd=stack.root, env=env, stdout=log, stderr=subprocess.STDOUT,
                       timeout=15, check=True)
        print("PASS official Sandbox doctor with private data root", flush=True)
        proc = subprocess.Popen([launcher, "serve"], cwd=stack.root, env=env,
                                stdout=log, stderr=subprocess.STDOUT)
        try:
            wait_for(proc, ready, "Standalone Sandbox")
            yield proc
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=20)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=10)
                raise


def probe_nsh(stack):
    # Give the client probe only the gateway address and API key, without
    # Mini's state directory or Sandbox token. Closing it must leave Mini running.
    env = {key: stack.env[key] for key in ("PATH", "HOME", "TMPDIR", "PERI_SWARM_API_KEY")}
    env["PERI_NSH_MINI_URL"] = f"http://{HOST}:{stack.gateway}"
    subprocess.run(["node", "--input-type=module", "-e", """
        const base = process.env.PERI_NSH_MINI_URL
        const health = await fetch(base + '/healthz')
        if (!health.ok || (await health.json()).status !== 'ok') throw new Error('healthz failed')
        const sessions = await fetch(base + '/v1/agents/sessions?limit=1', {
          headers: { Authorization: 'Bearer ' + process.env.PERI_SWARM_API_KEY,
            'OpenAI-Beta': 'agents=v1', 'x-peri-swarm-expect': '1' },
        })
        if (!sessions.ok || sessions.headers.get('x-peri-swarm-contract') !== '1') {
          throw new Error('external gateway contract failed')
        }
        await sessions.body?.cancel()
    """], cwd=ROOT, env=env, check=True, timeout=20)


def verify(stack, service):
    sample = secrets.token_bytes(32)
    with stack.up():
        probe_nsh(stack)
        session = stack.create()
        stack.turn(session, "[[tool:write]]")
        witness = stack.data / "workspace" / session[1:] / "witness.txt"
        require(witness.read_text() == "mini-local", "The packaged Mini failed to write its local workspace")
        code = secrets.token_hex(16)
        stack.turn(session, f"Remember the verification code {code} for our next turn. "
                   "Acknowledge receipt.")
        answers = stack.answers(session)
        require(answers and answers[-1] == "stub-code-saved", "Gateway did not reach the loopback model")
        print("PASS external NSH connection and native Mini model turn", flush=True)
        hosted, environment, sandbox = stack.create_hosted()
        files = f"/v1/agents/environments/{environment}/files"
        body = {"type": "inline", "path": "/workspace/proof.bin", "data": base64.b64encode(sample).decode()}
        with response(stack.gateway, files, stack.headers, body) as result:
            entry = json.load(result)
        require(entry["environment_id"] == environment and entry["size_bytes"] == len(sample),
                "Upload returned an unexpected environment or size")

    # Binding the gateway port proves it was released by Mini.
    with socket.create_server((HOST, stack.gateway)):
        require(service.poll() is None, "Stopping Mini terminated the external Sandbox")
        require(stack.sandbox_file(sandbox, "proof.bin") == sample, "Sandbox unavailable or file changed with Mini down")
    print("PASS hosted upload and direct Sandbox download while Mini is stopped", flush=True)

    with stack.up():
        stack.turn(session, "What verification code did I give you? Reply with the code only.")
        require(stack.answers(session)[-1] == code, "Mini did not recover previous messages")
        recovered = stack.request(hosted)
        require(recovered["environment"]["id"] == environment and recovered["sandbox"]["sandboxId"] == sandbox,
                "Hosted session lost its binding on restart")
        with response(stack.gateway, files, stack.headers) as result:
            require(entry in json.load(result)["data"], "Hosted file absent after restart")
        require(stack.sandbox_file(sandbox, "proof.bin") == sample, "Hosted file changed on restart")
    require(service.poll() is None, "Standalone Sandbox exited unexpectedly")
    print("PASS native Mini restart preserved the hosted binding and file", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profiles", required=True, type=Path, help="directory containing runtime/ and sandbox/")
    parser.add_argument("--keep", action="store_true", help="retain the private test directory for diagnosis")
    args = parser.parse_args()
    os.umask(0o077)
    # PGBoxDB uses a Unix socket under state/, so keep the prefix short.
    root = Path(tempfile.mkdtemp(prefix="mn-")).resolve()
    try:
        path, runtime = installed(args.profiles / "runtime", {
            "http:peri-swarm-mini": "peri-swarm-mini", "http:pgboxdb": "pgboxdb",
            "node": "node", "python": "python3",
        })
        sandbox_path, sandbox = installed(args.profiles / "sandbox", {"http:peri-sandbox": "peri-sandbox"})
        print("PASS mise tool locations for separate runtime and sandbox profiles", flush=True)
        stack = Mini(root)
        stack.command = [runtime["peri-swarm-mini"]]
        stack.env["PATH"] = path
        stack.gateway, stack.sandbox = 8080, 8081
        url, token = f"http://{HOST}:{stack.sandbox}", secrets.token_hex(32)
        with stack.provider(), sandbox_service(stack, sandbox["peri-sandbox"], sandbox_path, url, token) as service:
            stack.env.update(PERI_MINI_SANDBOX_URL=url, PERI_SWARM_BUN_TOKEN=token,
                             PERI_SWARM_API_KEY=secrets.token_hex(32))
            verify(stack, service)
    finally:
        if args.keep or (root / "state/supervisor.json").exists():
            print(f"Private test directory retained at {root}", file=sys.stderr)
        else:
            shutil.rmtree(root)


if __name__ == "__main__":
    main()
