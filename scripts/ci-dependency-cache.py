"""为 rust-cache 的依赖产物生成精确键，工作区依赖边交给 Cargo 校验。"""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import tomllib


def dependency_key(root, env, rustc, cargo):
    lock = tomllib.loads((root / "Cargo.lock").read_text(encoding="utf-8"))
    if lock["version"] not in (3, 4):
        raise ValueError("unsupported Cargo.lock format")
    external = [p for p in lock["package"] if "source" in p or "checksum" in p]
    if not external:
        raise ValueError("no external packages in Cargo.lock")

    manifest = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    # 只读取仓库内的构建配置。用户 Cargo 目录可能含凭证。
    files = [
        "rust-toolchain.toml", "scripts/cargo-rmcp-patched.sh",
        "scripts/ci-materialize-patches.sh", "scripts/prepare-peri-srt-patch.sh",
        "scripts/prepare-patch-cache.py",
    ]
    for pattern in (".cargo/**/*", "patches/*.patch"):
        files.extend(p.relative_to(root).as_posix() for p in root.glob(pattern) if p.is_file())

    prefixes = ("CARGO", "RUST", "CC", "CFLAGS", "CXX", "CMAKE")
    platform = {"IMAGEOS", "VCTOOLSVERSION", "WINDOWSSDKVERSION", "SDKROOT", "MACOSX_DEPLOYMENT_TARGET"}
    inputs = {
        "packages": sorted(external, key=lambda p: (p["name"], p["version"], p.get("source", ""))),
        "resolver": manifest["workspace"].get("resolver"),
        "profiles": manifest.get("profile"),
        "patch": manifest.get("patch"),
        "replace": manifest.get("replace"),
        "files": {name: hashlib.sha256((root / name).read_bytes()).hexdigest() for name in files},
        "rustc": rustc,
        "cargo": cargo,
        "env": {
            key: value for key, value in env.items()
            if (key.startswith(prefixes) or key.upper() in platform) and not key.endswith("_TOKEN")
        },
    }
    return hashlib.sha256(json.dumps(inputs, sort_keys=True).encode()).hexdigest()


if __name__ == "__main__":
    key = dependency_key(
        Path.cwd(), os.environ,
        subprocess.check_output(["rustc", "-vV"], text=True),
        subprocess.check_output(["cargo", "-V"], text=True),
    )
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        print(f"suffix=-deps-v1-{key}", file=output)
