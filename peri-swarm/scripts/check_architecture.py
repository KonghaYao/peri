#!/usr/bin/env python3
"""Fast import and size checks for production Swarm modules, before Cargo runs.

This is a source-level check of direct paths. It complements Cargo feature
checks, it does not attempt to resolve Rust macros, aliases, or dynamic calls.
"""
from __future__ import annotations

from pathlib import Path
import re
import sys

SWARM = Path(__file__).resolve().parents[1]
# Cross-crate dependencies have one owner or a short explicit list of adapters.
ADAPTERS = {
    "rivetkit": ("bootstrap", "dispatch/cluster"),
    "sqlx": ("store/postgres", "config_check/probe"),
    "peri_acp": ("actor/runtime",),
    "peri_acp_types": ("actor", "bootstrap/stores", "mcp_policy"),
    "axum": ("http", "bootstrap/ingress", "bootstrap_vaults/tls", "telemetry"),
    "opendal": ("artifacts/blob",),
    "opendal_http_transport_reqwest": ("artifacts/blob",),
}
# These modules cannot name a concrete scheduling backend or wire handler.
RESTRICTED = {
    "domain": {"http", "actor", "service", "dispatch", "gateway", "store", "scheduler",
               "bootstrap", "telemetry", "config", "sandbox", "vaults"},
    "http": {"actor", "bootstrap", "dispatch", "gateway", "scheduler"},
    "store": {"actor", "http", "service", "bootstrap", "dispatch", "gateway", "scheduler"},
    "memory": {"actor", "http", "bootstrap", "dispatch", "gateway", "scheduler", "service", "vaults"},
    "scheduler": {"actor", "http", "bootstrap", "dispatch", "gateway"},
    "service": {"actor", "http", "bootstrap", "gateway"},
    "dispatch/port": {"actor", "bootstrap", "http", "store", "gateway"},
    "dispatch/wire": {"actor", "bootstrap", "http", "store", "gateway"},
    "dispatch/local": {"bootstrap", "http", "gateway"},
    "dispatch/cluster": {"bootstrap", "http", "gateway"},
    "actor": {"bootstrap", "http", "gateway"},
}
COMPAT = {
    "actor/mod": "pub use crate::dispatch::cluster::actor as swarm;",
    "actor/service": "pub use crate::dispatch::local::{LocalOptions, LocalSessionDirectory, LocalStats};",
}


def inside(name: str, group: str) -> bool:
    return name == group or name.startswith(group + "/")


def production_source(text: str) -> str:
    # Standalone test modules are excluded by name below. Strip inline test
    # modules only, retaining production items located after the module.
    lines = []
    test = depth = 0
    for line in text.splitlines():
        if depth:
            depth += line.count("{") - line.count("}")
            continue
        stripped = line.strip()
        if stripped == "#[cfg(test)]":
            test = 1
            continue
        if test and re.match(r"(?:pub\s+)?mod\s+\w+\s*\{", stripped):
            depth = line.count("{") - line.count("}")
            test = 0
            continue
        if not stripped.startswith("#"):
            test = 0
        if stripped and not stripped.startswith("//"):
            lines.append(line.split("//", 1)[0])
    return "\n".join(lines)


def violations(name: str, source: str) -> list[str]:
    body = production_source(source)
    if name in COMPAT:
        body = body.replace(COMPAT[name], "")
    errors = []
    for dep, owners in ADAPTERS.items():
        if not any(inside(name, owner) for owner in owners) and re.search(
            rf"\b{dep}\s*::|\buse\s+{dep}\b", body
        ):
            errors.append(f"{dep} belongs to {', '.join(owners)}")
    # Include grouped imports, such as use crate::{actor::A, store::B}.
    imports = set(re.findall(r"\bcrate\s*::\s*(\w+)", body))
    for group in re.findall(r"\bcrate\s*::\s*\{([^;]+)\}", body):
        imports.update(re.findall(r"(?:^|,)\s*(\w+)", group))
    for owner, blocked in RESTRICTED.items():
        if inside(name, owner):
            errors.extend(f"cannot depend on crate::{item}" for item in sorted(imports & blocked))
    if name.startswith(("actor/", "service/", "dispatch/local/", "dispatch/cluster/")):
        if re.search(r"\bcrate::dispatch::(?:cluster|local)\b", body):
            errors.append("depend on SessionCommands instead of a concrete backend")
    return errors


def main() -> int:
    errors = []
    checked = count = 0
    for folder in ("src", "tests", "scripts"):
        for path in sorted((SWARM / folder).rglob("*")):
            if path.suffix not in (".rs", ".mjs", ".py") or "node_modules" in path.parts:
                continue
            rel = path.relative_to(SWARM)
            source = path.read_text(encoding="utf-8")
            count += 1
            if len(source.splitlines()) > 1000:
                errors.append(f"{rel} exceeds 1000 lines")
            if folder != "src" or re.search(r"(?:^|[/_])tests?(?:[/_.]|$)", str(rel)):
                continue
            name = path.relative_to(SWARM / "src").with_suffix("").as_posix()
            checked += 1
            errors.extend(f"{rel}: {msg}" for msg in violations(name, source))
    for error in errors:
        print(error, file=sys.stderr)
    print(f"Swarm: checked {checked} production files and {count} file lengths, {len(errors)} violations")
    return int(bool(errors))


if __name__ == "__main__":
    raise SystemExit(main())
