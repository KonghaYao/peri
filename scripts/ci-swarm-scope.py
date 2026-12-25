"""只有 PR 的全部候选目录都属于 Swarm 依赖图外的工作区成员时才返回成功。"""

import json
import os
from pathlib import Path
import sys


def independent_members(metadata):
    # 复用 Linux 为 nextest 生成的全特性图。按包 ID 遍历所有边，保留构建和开发依赖。
    root = Path(metadata["workspace_root"])
    if root != Path.cwd() or metadata["version"] != 1:
        raise ValueError("unexpected Cargo workspace or metadata version")
    packages = {pkg["id"]: pkg for pkg in metadata["packages"]}
    members = set(metadata["workspace_members"])
    (swarm,) = (key for key in members if packages[key]["name"] == "peri-swarm")
    nodes = {node["id"]: node["dependencies"] for node in metadata["resolve"]["nodes"]}
    if len(packages) != len(metadata["packages"]) or len(nodes) != len(metadata["resolve"]["nodes"]):
        raise ValueError("duplicate package ID")
    if not members <= nodes.keys() or not nodes[swarm]:
        raise ValueError("incomplete workspace graph")

    seen = set()
    pending = [swarm]
    while pending:
        key = pending.pop()
        if key in seen:
            continue
        seen.add(key)
        edges = nodes[key]
        if not isinstance(edges, list) or any(dep not in packages for dep in edges):
            raise ValueError("invalid dependency list")
        pending.extend(edges)

    # 目录名可能与包名不同，如 peri-sandbox-service 中的 peri-sandbox。
    dirs = {key: Path(pkg["manifest_path"]).parent for key, pkg in packages.items()}
    # 分类只传最外层目录。若其下还嵌有其他包，就不能据此确认文件归属。
    parents = {parent for path in dirs.values() if path.is_relative_to(root) for parent in path.parents}
    return {
        dirs[key].relative_to(root).as_posix()
        for key in members - seen if dirs[key] not in parents
    }


def main():
    changed = set(os.environ.get("SWARM_SOURCE_DIRS", "").split())
    try:
        with open("target/ci-cargo.json", encoding="utf-8") as source:
            independent = independent_members(json.load(source))
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"[swarm-features] Cannot verify dependencies ({error}), running all checks.")
        return 1

    print("[swarm-features] Outside the Swarm dependency graph:", *sorted(independent))
    if not changed or changed - independent:
        print("[swarm-features] Shared, affected or unknown inputs, running all checks.")
        return 1
    print("[swarm-features] Only independent sources changed, checking all four trees.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
