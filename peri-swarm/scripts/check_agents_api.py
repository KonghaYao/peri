#!/usr/bin/env python3
"""Compare static Swarm routes and type tags with local official SDK sources.

Run from the repository with python3 peri-swarm/scripts/check_agents_api.py
../openai-python/api.md --node-root ../node_modules/openai [--json].
Counts show declared handlers and tags only. Deployment, accepted fields, emitted
events, and observable behavior still need contract tests against a running Mini.
"""

from __future__ import annotations

import argparse
import json
import re
from pathlib import Path

SRC = Path(__file__).resolve().parents[1] / "src"


def operation(method: str, path: str) -> str:
    # Replace whole placeholder segments only. /agents/{id} cannot implement
    # /agents/history_stores, even if a router would dispatch that literal to it.
    return method.upper() + " " + re.sub(r"(?<=/)\{[^/{}]+\}(?=/|$)", "{}", path)


def sdk_routes(api: Path) -> dict[str, str]:
    routes = {}
    for number, line in enumerate(api.read_text(encoding="utf-8").splitlines(), 1):
        # Helpers such as sessions.stream compose existing HTTP methods.
        if "client.beta.agents." not in line or "<code title=" not in line:
            continue
        entry = re.search(r'<code title="(\w+) (/[^"]+)">client\.beta\.agents\.', line)
        if not entry:
            raise ValueError(f"unrecognized SDK operation at {api}:{number}")
        method, path = entry.groups()
        path = path if path.startswith("/v1/") else "/v1" + path
        routes.setdefault(operation(method, path), f"{method.upper()} {path} (api.md:{number})")
    if not routes:
        raise ValueError(f"no client.beta.agents HTTP methods in {api}")
    return routes


def rust_source(path: str) -> str:
    source = (SRC / path).read_text(encoding="utf-8")
    return re.sub(r"//[^\n]*|/\*.*?\*/", lambda m: "\n" * m[0].count("\n"), source, flags=re.S)


def gateway_routes() -> dict[str, str]:
    routes = module_routes("http/mod.rs", "fn gateway_router(")
    if ".merge(stores::routes())" in rust_source("http/mod.rs"):
        routes.update(module_routes("http/stores.rs", "fn routes("))
    return routes


def module_routes(module: str, marker: str) -> dict[str, str]:
    source = rust_source(module)
    start = source.index(marker)
    # Parse only direct Axum chains such as get(a::list).post(a::create).
    # Reject new registration syntax instead of silently losing operations.
    call = r"(\w+)\s*\(\s*([\w:]+)\s*\)"
    route = re.compile(r'\.route\s*\(\s*"([^"]+)"\s*,\s*((?:\.?\s*' + call + r"\s*)+),?\s*\)")
    routes = {}
    for found in re.compile(r"\.route\s*\(").finditer(source, start):
        number = source.count("\n", 0, found.start()) + 1
        match = route.match(source, found.start())
        if not match:
            raise ValueError(f"unrecognized route at src/{module}:{number}")
        path, chain = match.group(1, 2)
        if not re.match(r"/v1/(agents|vaults)(/|$)", path):
            continue
        for method, handler in re.findall(call, chain):
            if method == "fallback":
                continue
            if method not in {"get", "post", "delete", "put", "patch", "head", "options"}:
                raise ValueError(f"unrecognized method {method} at src/{module}:{number}")
            key = operation(method, path)
            if key in routes and not routes[key].startswith(handler + " "):
                raise ValueError(f"conflicting handlers for {key}")
            routes.setdefault(key, f"{handler} (src/{module}:{number})")
    if not routes:
        raise ValueError("no gateway routes found")
    return routes


def sdk_tags(source: str, union: str) -> dict[str, str]:
    """Read the direct type discriminator of each union member, not nested fields."""
    declaration = re.search(rf"^export type {union} =\s*([^;]+);", source, re.M)
    if not declaration:
        raise ValueError(f"no TypeScript union {union}")
    tags = {}
    for member in declaration[1].strip().lstrip("|").split("|"):
        name = member.strip()
        namespace, _, interface = name.rpartition(".")
        scope, indent = source, ""
        if namespace:
            block = re.search(rf"^export namespace {re.escape(namespace)} \{{(.*?)^\}}", source, re.M | re.S)
            if not block:
                raise ValueError(f"unresolved namespace {namespace}")
            scope, indent = block[1], "  "
        body = re.search(
            rf"^{indent}export interface {re.escape(interface)} \{{(.*?)^{indent}\}}",
            scope, re.M | re.S,
        )
        values = re.findall(rf"^{indent}  type\??: '([^']+)';", body[1], re.M) if body else []
        if len(values) != 1:
            raise ValueError(f"ambiguous or missing SDK type tag for {name}")
        tags.setdefault(values[0], name)
    return tags


def enum_tags(path: str, name: str) -> dict[str, str]:
    source = rust_source(path)
    block = re.search(rf'^#\[serde\(tag = "type"([^\n]*)\)\]\npub enum {name} \{{(.*?)^\}}', source, re.M | re.S)
    if not block:
        raise ValueError(f"missing tagged enum {name}")
    snake_case = 'rename_all = "snake_case"' in block[1]
    variants = re.findall(r'^(?:    #\[serde\(rename = "([^"]+)"\)\]\n)?    (\w+) \{', block[2], re.M)
    tags = {}
    for rename, variant in variants:
        if not rename and not snake_case:
            raise ValueError(f"missing explicit type tag on {name}::{variant}")
        tag = rename or re.sub(r"(?<!^)([A-Z])", r"_\1", variant).lower()
        tags[tag] = f"{name}::{variant}"
    if not tags or len(tags) != len(variants):
        raise ValueError(f"missing or duplicate type tags in {name}")
    if name == "OfficialEvent":
        sse = re.findall(r'Self::(\w+) \{ \.\. \} => "([^"]+)"', source)
        if {tag: f"{name}::{variant}" for variant, tag in sse} != tags:
            raise ValueError("SSE names and serialized event tags differ")
    return tags


def input_tags() -> dict[str, str]:
    # The request parser dispatches by constants. Exclude error messages,
    # rejected field names and the Peri-only elicitation extension.
    parser = rust_source("http/request/events.rs")
    definitions = parser + "\n" + rust_source("domain/input.rs")
    tags = {}
    for name, tag in re.findall(r'const (OFFICIAL_\w+_EVENT): &str = "(agent\.session\.input\.\w+)";', definitions):
        if re.search(rf"(?:==|!=)\s*(?:Some\()?{name}\b", parser):
            tags[tag] = name
    if not tags:
        raise ValueError("no official input dispatch constants found")
    return tags


def compare(sdk: dict[str, str], local: dict[str, str], present: str) -> dict:
    groups = {present: [], "missing": [], "extra": []}
    if present == "handler":
        groups["unsupported"] = []
    for key in sorted(sdk.keys() | local.keys()):
        if key not in sdk:
            status = "extra"
        elif key not in local:
            status = "missing"
        elif local[key].startswith("handlers::unsupported_resource "):
            status = "unsupported"
        else:
            status = present
        groups[status].append({"key": key, "sdk": sdk.get(key), "swarm": local.get(key)})
    return {"total": len(sdk), "counts": {k: len(v) for k, v in groups.items()}, "entries": groups}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("api", type=Path, help="openai-python/api.md")
    parser.add_argument("--node-root", type=Path, help="unpacked openai npm package")
    parser.add_argument("--json", action="store_true", help="emit a machine-readable report")
    args = parser.parse_args()
    try:
        sections = {"routes": compare(sdk_routes(args.api), gateway_routes(), "handler")}
        if args.node_root:
            source = (args.node_root / "src/resources/beta/agents/agents.ts").read_text(encoding="utf-8")
            for union, local in [
                ("AgentSessionEvent", enum_tags("domain/official.rs", "OfficialEvent")),
                ("AgentSessionInputParam", input_tags()),
                ("AgentSessionItem", enum_tags("domain/official_item.rs", "OfficialSessionItem")),
            ]:
                sections[union] = compare(sdk_tags(source, union), local, "declared")
    except (OSError, ValueError) as error:
        parser.error(str(error))

    if args.json:
        print(json.dumps(sections, indent=2))
        return
    print("Static declarations only. Extra entries are excluded from official totals.")
    for section, result in sections.items():
        counts = " ".join(f"{k}={v}" for k, v in result["counts"].items())
        print(f"\n{section} total={result['total']} {counts}")
        for status, entries in result["entries"].items():
            for entry in entries:
                label = entry["sdk"] if section == "routes" else entry["key"]
                print(f"  {status:11} {label or entry['key']}  {entry['swarm'] or '-'}")


if __name__ == "__main__":
    main()
