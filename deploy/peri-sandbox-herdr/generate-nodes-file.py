#!/usr/bin/env python3
"""Generate peri-sandbox NODES_FILE YAML from KonghaYao herdr-compose.yml ports.

Usage:
  generate-nodes-file.py herdr-compose.yml > nodes.generated.yml

Rules:
  - endpoint is always http://127.0.0.1:<controller-port>
  - token_env is <ID>_TOKEN with id uppercased and non-alnum → _
    (box-a → BOX_A_TOKEN; matches peri-sandbox compose-nodes)
  - no SSH fields (herdr-compose owns machine control)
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


def token_env_for(node_id: str) -> str:
    slug = re.sub(r"[^A-Za-z0-9]+", "_", node_id).strip("_").upper()
    return f"{slug}_TOKEN"


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    path = Path(sys.argv[1])
    data = yaml.safe_load(path.read_text()) or {}
    nodes_map = data.get("nodes") or {}
    out_nodes = []
    for node_id, spec in nodes_map.items():
        if not isinstance(spec, dict):
            continue
        ports = spec.get("ports") or []
        if not ports:
            print(f"skip {node_id}: no ports", file=sys.stderr)
            continue
        left = str(ports[0]).split(":", 1)[0]
        out_nodes.append(
            {
                "id": str(node_id),
                "endpoint": f"http://127.0.0.1:{left}",
                "token_env": token_env_for(str(node_id)),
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
