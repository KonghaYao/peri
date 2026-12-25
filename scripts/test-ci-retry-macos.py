#!/usr/bin/env python3
"""验证特权重跑策略，不调用 GitHub API。"""

import runpy
import unittest
from pathlib import Path


retry_job = runpy.run_path(str(Path(__file__).with_name("ci-retry-macos.py")))["retry_job"]
REPO = "org/peri"
SHA = "a" * 40


class RetryTests(unittest.TestCase):
    def setUp(self):
        self.run = dict(id=42, workflow_id=9, name="CI", path=".github/workflows/ci.yml",
                        run_attempt=1, status="completed", conclusion="failure",
                        event="push", head_branch="main", head_sha=SHA,
                        head_repository={"full_name": REPO}, pull_requests=[])
        self.runs = [dict(self.run, run_number=100)]
        self.mac = dict(id=71, name="Build (macos-latest)", labels=["macos-latest"],
                        head_sha=SHA, status="completed", conclusion="cancelled",
                        steps=[], runner_id=0, runner_name="",
                        created_at="2026-12-24T12:30:06Z", completed_at="2026-12-24T12:45:07Z")
        self.other = dict(name="Linux", status="completed", conclusion="success", head_sha=SHA)
        self.summary = dict(self.other, name="CI result", conclusion="failure")
        self.prs = [dict(number=4, state="open", base={"ref": "main"},
                         head=dict(repo={"full_name": REPO}, sha=SHA, ref="ci/fast"))]
        self.main = SHA

    def get(self, path):
        if path == "actions/runs/42/attempts/1/jobs?per_page=100":
            return dict(total_count=3, jobs=[self.mac, self.other, self.summary])
        if path == "git/ref/heads/main":
            return {"object": {"sha": self.main}}
        if path == "pulls?state=open&base=main&head=org%3Aci%2Ffast":
            return self.prs
        if path.startswith("actions/runs?"):
            return dict(total_count=len(self.runs), workflow_runs=self.runs)
        self.fail(path)

    def test_single_job_and_sandbox_labels(self):
        self.assertEqual(retry_job(self.run, REPO, self.get), 71)
        self.run.update(name="Peri Sandbox", path=".github/workflows/peri-sandbox.yml")
        self.summary.update(name="GitHub Release", conclusion="skipped")
        self.mac.update(name="Build (macos-aarch64)")
        for version in ("macos-15", "macos-latest"):
            self.mac.update(labels=[version])
            self.assertEqual(retry_job(self.run, REPO, self.get), 71)

    def test_ignore_cancellation_retries_tags_and_forks(self):
        for invalid in (dict(conclusion="cancelled"), dict(run_attempt=2), dict(event="workflow_dispatch"),
                        dict(head_branch="peri-sandbox-v1"), dict(path="other.yml"),
                        dict(head_repository={"full_name": "fork/peri"})):
            with self.subTest(invalid):
                self.assertIsNone(retry_job(dict(self.run, **invalid), REPO, self.fail))

    def test_only_unassigned_quarter_hour_timeout(self):
        for invalid in (dict(steps=[{}]), dict(runner_id=23), dict(runner_name="runner"),
                        dict(conclusion="failure"), dict(labels=["ubuntu-latest"]),
                        dict(completed_at="2026-12-24T12:32:10Z"), dict(head_sha="old")):
            with self.subTest(invalid):
                old = self.mac
                self.mac = dict(old, **invalid)
                self.assertIsNone(retry_job(self.run, REPO, self.get))
                self.mac = old
        self.other.update(conclusion="failure")
        self.assertIsNone(retry_job(self.run, REPO, self.get))

    def test_superseded_push_or_manual_rerun(self):
        self.main = "new"
        self.assertIsNone(retry_job(self.run, REPO, self.get))
        self.main = SHA
        self.runs[0].update(run_attempt=2)
        self.assertIsNone(retry_job(self.run, REPO, self.get))
        self.runs[0].update(run_attempt=1)
        self.runs.append(dict(self.runs[0], id=43, run_number=101))
        self.assertIsNone(retry_job(self.run, REPO, self.get))

    def test_only_current_open_pr(self):
        self.run.update(event="pull_request", head_branch="ci/fast")
        self.assertEqual(retry_job(self.run, REPO, self.get), 71)
        self.run.update(pull_requests=[{"number": 5}])
        self.assertIsNone(retry_job(self.run, REPO, self.get))
        self.run.update(pull_requests=[{"number": 4}])
        self.prs[0]["head"]["sha"] = "new"
        self.assertIsNone(retry_job(self.run, REPO, self.get))
        self.prs.clear()
        self.assertIsNone(retry_job(self.run, REPO, self.get))


if __name__ == "__main__":
    unittest.main()
