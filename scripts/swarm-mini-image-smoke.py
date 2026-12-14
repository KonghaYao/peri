#!/usr/bin/env python3
"""Run the two native Mini images through the repository's Compose deployment."""

import argparse
import http.client
import json
import os
from pathlib import Path
import platform
import re
import secrets
import subprocess
import tempfile

DEPLOY = Path(__file__).resolve().parents[1] / "deploy" / "peri-swarm-mini"
GATEWAY = "peri-swarm-mini"
SANDBOX = "peri-sandbox"


def docker(*args, env=None):
    return subprocess.check_output(["docker", *args], text=True, env=env).strip()


def request(port, method, path, expected, key=None, payload=None):
    # Connect to the published loopback port directly, ignoring HTTP proxies.
    headers = {}
    if key:
        headers["Authorization"] = f"Bearer {key}"
        headers["OpenAI-Beta"] = "agents=v1"
    if payload:
        headers["Content-Type"] = "application/json"
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    try:
        conn.request(method, path, json.dumps(payload) if payload else None, headers)
        response = conn.getresponse()
        body = response.read()
        if response.status != expected:
            raise RuntimeError(f"{method} {path} expected {expected}, got {response.status}")
        if key:
            return json.loads(body)
    finally:
        conn.close()


def check_api(port, key, create):
    request(port, "GET", "/healthz", 200)
    sessions = "/v1/agents/sessions"
    request(port, "GET", sessions, 401)
    name = "mini-image-smoke"
    if create:
        payload = {"logicalId": name, "environment": {"type": "none"}}
        created = request(port, "POST", sessions, 201, key, payload)
        if created.get("id") != name or not created.get("created"):
            raise RuntimeError("unexpected session creation receipt")
    session = request(port, "GET", f"{sessions}/{name}", 200, key)
    if session.get("id") != name or session.get("environment") != {"type": "none"}:
        raise RuntimeError("expected a persisted type=none session")
    return session["rootSessionId"]


def check_workflow(compose):
    # Exercise the installed runner without sending a model turn.
    payload = {
        "jsonrpc": "2.0", "id": 1, "method": "workflow/start",
        "params": {
            "cwd": "/tmp", "runId": "mini-smoke",
            "script": "export const meta = { name: 'smoke', description: 'runner check' }\nreturn 'ready'",
        },
    }
    events = compose(
        "exec", "-T", GATEWAY, "sh", "-ec",
        'printf "%s\\n" "$1" | timeout 15 node /usr/local/bin/peri-resources/workflow/*/dist/peri-workflow.js',
        "sh", json.dumps(payload),
    )
    for event in map(json.loads, events.splitlines()):
        if event.get("method") == "workflow/done":
            result = event["params"]
            if result["status"] == "completed" and result["returnValue"] == "ready":
                return
    raise RuntimeError("the bundled workflow runner did not complete a local script")


def check_pgboxdb(compose):
    def query(command):
        return json.loads(compose("exec", "-T", GATEWAY, "pgboxdb", "--json", command))

    if query("version")["pgboxdb_version"] != "0.2.0":
        raise RuntimeError("unexpected PGBoxDB release")
    status = query("status")
    if not status["running"] or status["port"] != 5432 or status["durability"] != "full":
        raise RuntimeError("expected a running PGBoxDB with full durability")
    catalog = {db["name"]: db for db in query("ls")}
    for name in ("peri_session", "peri_swarm_state"):
        db = catalog[name]
        if db["status"] != "ready" or db["ttl"] != "unlimited" or db["expires_at"] is not None:
            raise RuntimeError(f"expected a permanent, ready PGBoxDB store: {name}")


def smoke(directory, gateway, sandbox):
    project = f"mini-smoke-{secrets.token_hex(8)}"
    key = secrets.token_hex(32)
    token = secrets.token_hex(32)
    # Isolate both Compose interpolation and env_file from any operator secrets.
    env = {k: v for k, v in os.environ.items() if not k.startswith(("PERI_", "COMPOSE_"))}
    envfile = directory / ".env"
    envfile.write_text(
        f"PERI_SWARM_API_KEY={key}\nPERI_SANDBOX_TOKEN={token}\nPERI_SWARM_PORT=0\n"
    )
    settings = directory / "config" / "settings.json"
    settings.parent.mkdir()
    template = (DEPLOY / "config" / "settings.example.json").read_text()
    settings.write_text(
        template.replace("REPLACE-WITH-PROVIDER-KEY", "no-external-provider")
        .replace("REPLACE-WITH-MODEL-ID", "smoke-model")
        .replace("https://api.openai.com/v1", "http://127.0.0.1:1/v1")
    )
    # Only this synthetic settings file needs to be readable by container UID 10001.
    settings.chmod(0o644)
    override = directory / "images.json"
    services = {
        GATEWAY: {"image": gateway, "restart": "no"},
        SANDBOX: {"image": sandbox, "restart": "no"},
    }
    override.write_text(json.dumps({"services": services}))

    def compose(*args):
        return docker(
            "compose", "--project-directory", directory, "--project-name", project,
            "--env-file", envfile, "-f", DEPLOY / "docker-compose.yml", "-f", override,
            *args, env=env,
        )

    def start():
        compose("up", "--no-build", "--pull", "never", "-d", "--wait", "--wait-timeout", "360")
        # The marker is published only after structural validation, gateway
        # startup and the read-only checks of both stores and the sandbox.
        compose("exec", "-T", GATEWAY, "sh", "-ec", 'test -f "$HOME/.gateway-ready"')
        check_pgboxdb(compose)
        if published_ports(SANDBOX):
            raise RuntimeError("sandbox must not publish ports")
        published = published_ports(GATEWAY)
        if set(published) != {"8080/tcp"} or len(published["8080/tcp"]) != 1:
            raise RuntimeError("only the gateway HTTP port should be published")
        binding = published["8080/tcp"][0]
        if binding["HostIp"] != "127.0.0.1":
            raise RuntimeError("gateway was published outside loopback")
        return int(binding["HostPort"])

    def published_ports(service):
        container = compose("ps", "-q", service)
        ports = json.loads(docker("inspect", "-f", "{{json .NetworkSettings.Ports}}", container))
        return {target: hosts for target, hosts in ports.items() if hosts}

    compose("config", "--quiet")
    try:
        print("Starting Mini with an empty PGBoxDB volume", flush=True)
        identity = check_api(start(), key, create=True)
        check_workflow(compose)
        print("Restarting the gateway and checking session persistence", flush=True)
        compose("stop", GATEWAY)
        if not identity or check_api(start(), key, create=False) != identity:
            raise RuntimeError("session identity changed across gateway restart")
        logs = compose("logs", "--no-color")
        if any(secret in logs for secret in (key, token, "no-external-provider")) or re.search(
            r"postgres(?:ql)?://[^/\s@]+:[^/\s@]+@", logs
        ):
            raise RuntimeError("a credential leaked into container logs")
    finally:
        # Only ever remove the unique, short-lived smoke project's own volumes.
        compose("down", "--volumes")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gateway_image")
    parser.add_argument("sandbox_image")
    parser.add_argument("arch", choices=["amd64", "arm64"])
    args = parser.parse_args()
    host = {"x86_64": "amd64", "aarch64": "arm64", "arm64": "arm64"}.get(platform.machine())
    if host != args.arch:
        parser.error("run on a native host of the target architecture")
    for image in (args.gateway_image, args.sandbox_image):
        actual = docker("image", "inspect", "--format", "{{.Os}}/{{.Architecture}}", image)
        if actual != f"linux/{host}":
            parser.error(f"unexpected native image platform {actual}")
    with tempfile.TemporaryDirectory(prefix="peri-mini-smoke-") as tmp:
        smoke(Path(tmp), args.gateway_image, args.sandbox_image)
    print(f"Mini linux/{host}: PGBoxDB, dependency probes, auth, workflow and session persistence passed")


if __name__ == "__main__":
    main()
