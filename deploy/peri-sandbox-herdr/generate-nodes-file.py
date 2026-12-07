#!/usr/bin/env python3
"""Generate peri-sandbox NODES_FILE YAML from KonghaYao herdr-compose.yml ports.

Usage:
  generate-nodes-file.py herdr-compose.yml > nodes.generated.yml

Rules (must stay aligned with `peri-sandbox compose-nodes` /
`peri_sandbox::v1::compose_inventory`):
  - herdr-compose `version` must be 1
  - endpoint is always http://127.0.0.1:<controller-port>
  - port pair is controller:remote; both sides must be non-zero decimals
  - token_env is <ID>_TOKEN with id uppercased and non-alnum → _
    (box-a → BOX_A_TOKEN; matches peri-sandbox compose-nodes)
  - node id must match peri-sandbox valid_name: 1..=64 of [A-Za-z0-9_-]
  - no SSH fields (herdr-compose owns machine control)

Prefer `peri-sandbox compose-nodes -f …` when the binary is available; this
script is the offline twin and must not drift.
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

try:
    import yaml
except ImportError:
    print("PyYAML required: pip install pyyaml", file=sys.stderr)
    sys.exit(2)

VALID_NAME = re.compile(r"^[A-Za-z0-9_-]{1,64}$")
# Match compose_inventory: any decimal digits, then reject 0 / out-of-range.
PORT_PAIR = re.compile(r"^([0-9]+):([0-9]+)$")


def token_env_for(node_id: str) -> str:
    # Mirror compose_inventory::default_token_env: '-'|'.' → '_', other non-alnum → '_'.
    name: list[str] = []
    for ch in node_id:
        if ch in "-.":
            name.append("_")
        elif ch.isalnum() or ch == "_":
            name.append(ch.upper())
        else:
            name.append("_")
    return "".join(name) + "_TOKEN"


def parse_local_port(spec: object, node_id: str) -> int:
    text = str(spec)
    match = PORT_PAIR.fullmatch(text)
    if not match:
        raise ValueError(
            f"nodes.{node_id}.ports: expected controller:remote TCP pair, got {spec!r}"
        )
    local = int(match.group(1))
    remote = int(match.group(2))
    if local < 1 or remote < 1 or local > 65535 or remote > 65535:
        raise ValueError(f"nodes.{node_id}.ports: TCP port out of range in {spec!r}")
    return local


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    path = Path(sys.argv[1])
    data = yaml.safe_load(path.read_text()) or {}
    version = data.get("version")
    # Reject bool/float that Python would treat as equal to 1 (compose-nodes is i64).
    if type(version) is not int or version != 1:
        print("herdr-compose version must be 1", file=sys.stderr)
        return 1
    nodes_map = data.get("nodes") or {}
    if not isinstance(nodes_map, dict):
        print("herdr-compose nodes must be a mapping", file=sys.stderr)
        return 1
    out_nodes = []
    for node_id, spec in nodes_map.items():
        node_id = str(node_id)
        if not VALID_NAME.fullmatch(node_id):
            print(
                f"compose node id `{node_id}` is not a valid peri-sandbox node name",
                file=sys.stderr,
            )
            return 1
        if not isinstance(spec, dict):
            continue
        ports = spec.get("ports") or []
        if not ports:
            print(f"skip {node_id}: no ports", file=sys.stderr)
            continue
        try:
            local = parse_local_port(ports[0], node_id)
        except ValueError as error:
            print(str(error), file=sys.stderr)
            return 1
        out_nodes.append(
            {
                "id": node_id,
                "endpoint": f"http://127.0.0.1:{local}",
                "token_env": token_env_for(node_id),
            }
        )
    if not out_nodes:
        print("no nodes with ports", file=sys.stderr)
        return 1
    # Stable order matches peri-sandbox compose-nodes.
    out_nodes.sort(key=lambda node: node["id"])
    yaml.safe_dump({"nodes": out_nodes}, sys.stdout, sort_keys=False)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
