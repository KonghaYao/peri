#!/usr/bin/env python3
"""只为尚未拿到执行机、约 15 分钟后取消的首次 macOS 任务申请一次重跑。"""

import json
import os
import subprocess
from datetime import datetime
from pathlib import Path
from urllib.parse import urlencode


WORKFLOWS = {
    ".github/workflows/ci.yml": ("Build (macos-latest)", ("macos-latest",)),
    ".github/workflows/peri-sandbox.yml": ("Build (macos-aarch64)", ("macos-15", "macos-latest")),
}


def unassigned(job, labels):
    if (job["conclusion"] != "cancelled" or job["steps"] != []
            or job["runner_id"] not in (0, None) or job["runner_name"]
            or len(job["labels"]) != 1 or job["labels"][0] not in labels):
        return False
    created = datetime.fromisoformat(job["created_at"].replace("Z", "+00:00"))
    finished = datetime.fromisoformat(job["completed_at"].replace("Z", "+00:00"))
    return 900 <= (finished - created).total_seconds() <= 930


def current_head(run, repo, get):
    if run["event"] == "push":
        return get("git/ref/heads/main")["object"]["sha"] == run["head_sha"]

    # workflow_run.pull_requests 可能为空，由最新未合并的同仓 PR 反查。
    query = urlencode(dict(state="open", base="main", head=repo.split("/")[0] + ":" + run["head_branch"]))
    prs = get("pulls?" + query)
    if len(prs) != 1:
        return False
    pr = prs[0]
    linked = {p["number"] for p in run["pull_requests"]}
    return (
        pr["state"] == "open" and pr["base"]["ref"] == "main"
        and (pr["head"]["repo"] or {}).get("full_name") == repo
        and pr["head"]["ref"] == run["head_branch"] and pr["head"]["sha"] == run["head_sha"]
        and (not linked or pr["number"] in linked)
    )


def retry_job(run, repo, get):
    # 主动取消整次运行、手动重跑、fork、标签与手动发布都不在自动恢复范围。
    if (run["path"] not in WORKFLOWS or run["run_attempt"] != 1
            or run["status"] != "completed" or run["conclusion"] != "failure"
            or (run["head_repository"] or {}).get("full_name") != repo
            or run["event"] not in ("pull_request", "push")
            or (run["event"] == "push" and run["head_branch"] != "main")):
        return None

    target, labels = WORKFLOWS[run["path"]]
    response = get(f"actions/runs/{run['id']}/attempts/1/jobs?per_page=100")
    jobs = response["jobs"]
    if len(jobs) != response["total_count"]:
        return None
    candidates = [job for job in jobs if job["name"] == target]
    if len(candidates) != 1 or not unassigned(candidates[0], labels):
        return None
    for job in jobs:
        if job["status"] != "completed" or job["head_sha"] != run["head_sha"]:
            return None
        if job["name"] == target or job["conclusion"] in ("success", "skipped"):
            continue
        # CI result 汇总了矩阵的取消；其他失败必须留给人工排查。
        if not (run["name"] == "CI" and job["name"] == "CI result" and job["conclusion"] == "failure"):
            return None

    if not current_head(run, repo, get):
        return None
    # 再读一次实时状态，避免延迟事件、同 SHA 新运行和已手动重跑的旧事件。
    query = urlencode(dict(event=run["event"], branch=run["head_branch"], head_sha=run["head_sha"], per_page=100))
    response = get("actions/runs?" + query)
    runs = response["workflow_runs"]
    if len(runs) != response["total_count"]:
        return None
    latest = max((r for r in runs if r["workflow_id"] == run["workflow_id"]),
                 key=lambda r: r["run_number"], default=None)
    if (latest and latest["id"] == run["id"] and latest["run_attempt"] == 1
            and latest["status"] == "completed" and latest["conclusion"] == "failure"):
        return candidates[0]["id"]
    return None


def main():
    repo = os.environ["GITHUB_REPOSITORY"]
    run = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())["workflow_run"]

    def get(path):
        return json.loads(subprocess.check_output(["gh", "api", f"repos/{repo}/{path}"]))

    job = retry_job(run, repo, get)
    if job is None:
        print("No eligible macOS queue timeout.")
        return
    print(f"Retrying macOS job {job} once for run {run['id']}.")
    subprocess.run(["gh", "api", "--method", "POST", f"repos/{repo}/actions/jobs/{job}/rerun"], check=True)


if __name__ == "__main__":
    main()
