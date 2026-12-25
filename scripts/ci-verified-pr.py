#!/usr/bin/env python3
"""仅在单次 squash 推送与近期同仓 PR 的实际验证输入一致时复用结果。"""

import json
import os
import re
import subprocess
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path

# 对应工作流中的稳定任务名及 runs-on。未知配置回退到完整验证。
MATRIX = {
    "ci": {
        "Build (ubuntu-latest)": "ubuntu-24.04",
        "Build (windows-latest)": "windows-latest",
        "Build (macos-latest)": "macos-latest",
        "E2E replay (Linux)": "ubuntu-24.04",
    },
    "peri-sandbox": {
        "Build (linux-x86_64)": "ubuntu-24.04",
        "Build (linux-aarch64)": "ubuntu-24.04",
        "Build (macos-aarch64)": "macos-15",
    },
}
REQUIRED = {
    "ci": {"Classify changes", "Workflow sidecar / Build workflow sidecar", "CI result"},
    "peri-sandbox": {"Test (linux-x86_64)"},
}


def timestamp(value):
    return datetime.fromisoformat(value.replace("Z", "+00:00"))


def verified_run(workflow, repo, sha, before, tree, get, now):
    """只读 GitHub 记录。既不执行也不下载 PR 的代码或产物。"""
    pulls = get(f"commits/{sha}/pulls")
    if len(pulls) != 1:
        return None
    pr = pulls[0]
    if not (pr["merged_at"] and pr["merge_commit_sha"] == sha
            and pr["base"]["ref"] == "main" and pr["base"]["sha"] == before
            and pr["base"]["repo"]["full_name"] == pr["head"]["repo"]["full_name"] == repo):
        return None
    head = pr["head"]["sha"]
    if not re.fullmatch("[0-9a-f]{40}", head):
        return None
    response = get(f"actions/runs?event=pull_request&head_sha={head}&per_page=100")
    runs = response["workflow_runs"]
    if len(runs) != response["total_count"]:
        return None
    # 不能因最后一次运行失败或仍在排队，就退回到以前的绿灯。
    run = max((r for r in runs if r["path"] == f".github/workflows/{workflow}.yml"),
              key=lambda r: r["run_number"], default=None)
    if not (run and run["event"] == "pull_request" and run["head_sha"] == head
            and run["head_repository"]["full_name"] == repo and run["head_branch"] == pr["head"]["ref"]
            and run["status"] == "completed" and run["conclusion"] == "success"
            and now - timedelta(hours=24) <= timestamp(run["created_at"])
            <= timestamp(run["updated_at"]) <= timestamp(pr["merged_at"]) <= now):
        return None

    result = get(f"actions/runs/{run['id']}/jobs?filter=latest&per_page=100")
    jobs = {j["name"]: j for j in result["jobs"]}
    if len(jobs) != len(result["jobs"]) or len(jobs) != result["total_count"]:
        return None
    for name in REQUIRED[workflow] | MATRIX[workflow].keys():
        job = jobs.get(name)
        if not job or job["conclusion"] != "success" or job["head_sha"] != head:
            return None
    # 标记来自每个任务实际检出的 Git 树，需完整覆盖且精确命中依赖缓存。
    # 同一棵树也锁定了工作流、构建配置、工具链锁和补丁。
    marker = f"Validated input PR {pr['number']} tree {tree}"
    for name, label in MATRIX[workflow].items():
        job = jobs[name]
        if job["labels"] != [label] or not any(
            s["name"] == marker and s["conclusion"] == "success" for s in job["steps"]
        ):
            return None
    return run["id"]


def push_run(workflow, repo, sha, before, get):
    # 仅接受单父提交、一次只前进一个提交的主线推送。二层检出足以确认父提交。
    rev = subprocess.check_output(["git", "show", "-s", "--format=%H %P %T", "HEAD"], text=True)
    fields = rev.split()
    if len(fields) != 3 or fields[:2] != [sha, before]:
        return None
    return verified_run(workflow, repo, sha, before, fields[2], get, datetime.now(timezone.utc))


def main():
    repo = os.environ["GITHUB_REPOSITORY"]

    def get(path):
        raw = subprocess.check_output(["gh", "api", f"repos/{repo}/{path}"], timeout=15)
        return json.loads(raw)

    run_id = None
    if (os.environ["GITHUB_EVENT_NAME"] == "push" and os.environ["GITHUB_REF"] == "refs/heads/main"
            and os.environ["GITHUB_RUN_ATTEMPT"] == "1"):
        try:
            event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
            if not event["forced"] and not event["created"]:
                run_id = push_run(sys.argv[1], repo, os.environ["GITHUB_SHA"], event["before"], get)
        except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError, AttributeError) as error:
            print(f"::warning::Unable to verify previous run ({type(error).__name__}), building from source.")
    if type(run_id) is int and run_id > 0:
        url = f"{os.environ['GITHUB_SERVER_URL']}/{repo}/actions/runs/{run_id}"
        message = f"复用同一 Git 树的 [PR 验证及产物]({url})。手动重跑此工作流会重新构建。"
        print(message)
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
            print(message, file=summary)
        with open(os.environ["GITHUB_OUTPUT"], "a") as out:
            print(f"run={run_id}", file=out)
    else:
        print("No reusable full PR validation. Keep the normal workflow.")


if __name__ == "__main__":
    main()
