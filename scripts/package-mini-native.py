#!/usr/bin/env python3
"""Package the Mini gateway and emit locked, relocatable mise configurations."""

import argparse
import gzip
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import tomllib
from zipfile import ZIP_DEFLATED, ZIP_STORED, ZipFile, ZipInfo

ROOT = Path(__file__).resolve().parents[1]
NATIVE = ROOT / "deploy/peri-mini-native"
PLATFORMS = {"linux-x86_64": 62, "linux-aarch64": 183}


def read(root, name):
    path = root / name
    if not path.is_file() or path.resolve() != root.resolve() / name:
        raise ValueError(f"Missing or linked release input: {path}")
    return path.read_bytes()


def binary(folder, name, platform):
    data = read(folder, name)
    # ELF64, little endian, ET_EXEC or PIE, and a matching e_machine.
    if (not data.startswith(b"\x7fELF\x02\x01\x01") or len(data) < 64
            or int.from_bytes(data[16:18], "little") not in (2, 3)
            or int.from_bytes(data[18:20], "little") != PLATFORMS[platform]
            or not os.access(folder / name, os.X_OK)):
        raise ValueError(f"Expected an executable {platform} ELF for {name}")
    return data


def workflow(folder):
    # Source the same Rust identity contract used by the agent release.
    info = subprocess.check_output([
        "bash", "-euo", "pipefail", "-c",
        'source scripts/lib/workflow-identity.sh; workflow_identity_load; '
        'printf "%s\\n" "$workflow_sidecar_dir/$workflow_identity" "$workflow_pin" "$workflow_entry_rel"',
    ], cwd=ROOT, text=True)
    directory, expected, entry = info.splitlines()
    data = read(folder, f"{directory}/{entry}")
    if sha256(data).hexdigest() != expected:
        raise ValueError("Workflow bundle does not match the Rust SHA-256")
    meta = read(folder, f"{directory}/package.json")
    subprocess.run([
        "bash", "-euo", "pipefail", "-c",
        "source scripts/lib/workflow-identity.sh; workflow_identity_load; workflow_metadata_check",
    ], input=meta, cwd=ROOT, check=True)
    return {f"bin/{directory}/{entry}": data, f"bin/{directory}/package.json": meta}


def members(folder, version, platform):
    common = {"RMCP-LICENSE": read(NATIVE, "RMCP-LICENSE"),
              "README.md": read(NATIVE, "README.md"), "LICENSE": read(ROOT, "LICENSE"),
              "VERSION": (version + "\n").encode()}
    supervisor = read(ROOT, "scripts/mini.py")
    if b"PERI_MINI_SANDBOX_URL" not in supervisor:
        raise ValueError("This Mini supervisor does not support independent Sandbox deployment")
    # Only explicit inputs. Sandbox and PGBoxDB have independent upstream releases.
    return {**common, "bin/peri-swarm": binary(folder, "peri-swarm", platform),
            "bin/peri-swarm-mini": read(NATIVE, "peri-swarm-mini"),
            "scripts/mini.py": supervisor, "scripts/mini_pg.py": read(ROOT, "scripts/mini_pg.py"),
            "WORKFLOW-ENGINE-LICENSE": read(NATIVE, "WORKFLOW-ENGINE-LICENSE"),
            **workflow(folder)}


def archive(output, top, files):
    # Fixed member order and metadata. Identical inputs yield byte-identical files.
    path = output / (top + ".tar.gz")
    with path.open("xb") as raw, gzip.GzipFile(filename="", fileobj=raw, mode="wb", mtime=0, compresslevel=6) as gz:
        with tarfile.open(fileobj=gz, mode="w", format=tarfile.GNU_FORMAT) as tar:
            for name, data in sorted(files.items()):
                item = tarfile.TarInfo(f"{top}/{name}")
                item.size = len(data)
                item.mode = 0o755 if name in ("bin/peri-swarm", "bin/peri-swarm-mini") else 0o644
                tar.addfile(item, io.BytesIO(data))
    return path


def checksum(path):
    digest = sha256(path.read_bytes()).hexdigest()
    (path.parent / (path.name + ".sha256")).write_text(f"{digest}  {path.name}\n")


def toml_table(rows, title, values):
    rows.append(f"\n[{title}]")
    for name, value in values.items():
        if not isinstance(value, (str, int, list)):
            raise ValueError(f"Unsupported field {title}.{name}")
        rows.append(f"{name} = {json.dumps(value)}")


def profile(role, platform, local=None):
    """Project only required tools from the repository locks into one host's config."""
    target = {"linux-x86_64": "linux-x64", "linux-aarch64": "linux-arm64"}[platform]
    configuration = tomllib.loads(read(ROOT, "mise.toml").decode())
    config = [f'min_version = "{configuration["min_version"]}"', '', '[settings]', 'auto_install = false']
    lock = ['# Projected from the Peri mise locks. Keep with mise.toml.', 'lockfile_version = 5']
    if role != "client":
        packages = ["ca-certificates", "git", "ripgrep", "bash"]
        packages += ["bubblewrap", "socat"] if role == "sandbox" else ["libstdc++6"]
        toml_table(config, "bootstrap.packages", {f'"apt:{p}"': "latest" for p in packages})
    tools = {"runtime": ["node", "python", "http:pgboxdb"],
             "sandbox": ["http:peri-sandbox"], "client": ["node"]}[role]
    for name in tools:
        source = "mise.mini" if name.startswith("http:") else "mise"
        source_lock = tomllib.loads(read(ROOT, source + ".lock").decode())
        if source_lock["lockfile_version"] != 5:
            raise ValueError("Review the mise lock schema before packaging")
        spec = tomllib.loads(read(ROOT, source + ".toml").decode())["tools"][name]
        pinned, = source_lock["tools"][name]
        version = spec["version"] if isinstance(spec, dict) else spec
        if version != pinned["version"]:
            raise ValueError(f"Lock out of date for {name}")
        entry = pinned["platforms." + target]
        if not re.fullmatch(r"sha256:[0-9a-f]{64}", entry["checksum"]):
            raise ValueError(f"Missing SHA-256 for {name}")
        key = f'tools."{name}"'
        if isinstance(spec, dict):
            fields = {k: v for k, v in spec.items() if k != "platforms"}
            if spec["platforms"][target] != entry:
                raise ValueError(f"Platform lock out of date for {name}")
            toml_table(config, key, fields)
            toml_table(config, key + ".platforms." + target, entry)
        else:
            toml_table(config, key, {"version": version})
        toml_table(lock, f"[{key}]", {k: v for k, v in pinned.items() if k != "options" and not k.startswith("platforms.")})
        if "options" in pinned:
            toml_table(lock, key + ".options", pinned["options"])
        toml_table(lock, key + f'."platforms.{target}"', entry)

    if local:
        name, version, filename, digest, bin_path = local
        # A re-packed local candidate cannot collide with a previously installed
        # version. Do not serialize the build machine's absolute working path.
        if not re.fullmatch("[a-zA-Z0-9._+-]+[.]tar[.]gz", filename) or not re.fullmatch("[a-f0-9]{64}", digest):
            raise ValueError("Invalid local archive coordinate")
        version = f"{version}+{digest[:12]}"
        key = f'tools."http:{name}"'
        entry = {"url": "file://{{config_root | urlencode}}/" + filename, "checksum": "sha256:" + digest}
        toml_table(config, key, {"version": version, "strip_components": 1, "bin_path": bin_path})
        toml_table(config, key + ".platforms." + target, entry)
        toml_table(lock, f"[{key}]", {"version": version, "backend": "http:" + name, "specifiers": [version]})
        toml_table(lock, key + ".options", {"strip_components": "1"})
        toml_table(lock, key + f'."platforms.{target}"', entry)
    config.extend(["", read(NATIVE, role + ".toml").decode().strip()])
    files = {f"{role}/mise.toml": ("\n".join(config) + "\n").encode(),
             f"{role}/mise.lock": ("\n".join(lock) + "\n").encode()}
    for data in files.values():
        tomllib.loads(data.decode())
    return files


def write_bundle(path, files):
    with ZipFile(path, "x") as bundle:
        for name, data in sorted(files.items()):
            method = ZIP_STORED if name.endswith(".tar.gz") else ZIP_DEFLATED
            info = ZipInfo(name)
            info.external_attr = 0o100644 << 16
            bundle.writestr(info, data, compress_type=method)
    checksum(path)


def check_version(version):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z]+(?:[.-][0-9A-Za-z]+)*)?", version):
        raise ValueError("Expected a numeric release version, optionally with a prerelease suffix")


def publish(staging, output):
    artifacts = sorted(staging.iterdir())
    if any(os.path.lexists(output / f.name) for f in artifacts):
        raise FileExistsError("Release artifacts already exist. Use an empty output directory")
    for f in artifacts:
        os.link(f, output / f.name)
        print(output / f.name)


def package_client(source, version, platform, output):
    """Wrap an existing NSH release. Keep its bytes, permissions and web assets intact."""
    check_version(version)
    data = read(source.parent, source.name)
    local = ("peri-nsh", version, source.name, sha256(data).hexdigest(), "tui")
    files = profile("client", platform, local)
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tar:
        seen = {}
        roots = set()
        for item in tar:
            path = Path(item.name)
            if (not path.parts or path.is_absolute() or ".." in path.parts or path in seen
                    or not (item.isdir() or item.isfile()) or (item.isfile() and len(path.parts) < 2)):
                raise ValueError(f"Unsafe NSH archive member: {item.name}")
            roots.add(path.parts[0])
            seen[path] = item
        if len(roots) != 1:
            raise ValueError("Expected a single NSH release directory")
        root = roots.pop()
        for name in ("start.mjs", "tui/peri-nsh"):
            path = Path(root) / name
            if path not in seen:
                raise ValueError(f"Missing NSH entry: {name}")
            item = seen[path]
            if not item.isfile() or not item.size or (name.startswith("tui/") and not item.mode & 0o111):
                raise ValueError(f"Invalid NSH entry: {name}")
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as temp:
        write_bundle(Path(temp) / f"peri-nsh-mise-{platform}.zip", {
            "README.md": read(NATIVE, "README.md"), f"client/{source.name}": data, **files,
        })
        publish(Path(temp), output)


def package(folder, version, platform, output):
    check_version(version)
    files = members(folder, version, platform)
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as temp:
        tar = archive(Path(temp), f"peri-swarm-mini-{platform}", files)
        checksum(tar)
        data = tar.read_bytes()
        local = ("peri-swarm-mini", version, tar.name, sha256(data).hexdigest(), "bin")
        write_bundle(Path(temp) / f"peri-mini-mise-{platform}.zip", {
            "README.md": read(NATIVE, "README.md"),
            "runtime/settings.example.json": read(ROOT, "deploy/peri-swarm-mini/config/settings.example.json"),
            f"runtime/{tar.name}": data, **profile("runtime", platform, local), **profile("sandbox", platform),
        })
        publish(Path(temp), output)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    inputs = parser.add_mutually_exclusive_group(required=True)
    inputs.add_argument("--bin-dir", type=Path)
    inputs.add_argument("--client-archive", type=Path)
    parser.add_argument("--version", required=True)
    parser.add_argument("--platform", choices=PLATFORMS, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.client_archive:
        package_client(args.client_archive, args.version, args.platform, args.output)
    else:
        package(args.bin_dir, args.version, args.platform, args.output)
