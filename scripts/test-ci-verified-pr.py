#!/usr/bin/env python3
"""同树复用的边界。所有 GitHub 响应均来自本地测试数据。"""

import runpy
import unittest
from datetime import datetime, timedelta, timezone
from pathlib import Path
from unittest.mock import patch

module = runpy.run_path(str(Path(__file__).with_name("ci-verified-pr.py")))
REPO = "org/peri"
TIP, BASE, HEAD, TREE = (c * 40 for c in "abcd")
NOW = datetime(2026, 12, 25, tzinfo=timezone.utc)


class VerificationTests(unittest.TestCase):
    def setUp(self):
        self.pr = dict(number=7, merged_at=NOW.isoformat(), merge_commit_sha=TIP,
                       base=dict(ref="main", sha=BASE, repo=dict(full_name=REPO)),
                       head=dict(ref="test", sha=HEAD, repo=dict(full_name=REPO)))
        self.run = dict(id=12, run_number=9, path=".github/workflows/ci.yml",
                        head_sha=HEAD, head_branch="test", head_repository=dict(full_name=REPO),
                        event="pull_request", status="completed", conclusion="success",
                        created_at=(NOW - timedelta(hours=1)).isoformat(), updated_at=NOW.isoformat())
        self.runs = [self.run]
        self.prepare("ci")

    def prepare(self, kind):
        self.kind = kind
        self.run["path"] = f".github/workflows/{kind}.yml"
        matrix = module["MATRIX"][kind]
        self.jobs = [
            dict(name=name, conclusion="success", head_sha=HEAD, labels=[matrix.get(name)],
                 steps=[dict(name=f"Validated input PR 7 tree {TREE}", conclusion="success")])
            for name in [*matrix, *module["REQUIRED"][kind]]
        ]

    def get(self, path):
        if path == f"commits/{TIP}/pulls":
            return [self.pr]
        if path == f"actions/runs?event=pull_request&head_sha={HEAD}&per_page=100":
            return dict(total_count=len(self.runs), workflow_runs=self.runs)
        if path == "actions/runs/12/jobs?filter=latest&per_page=100":
            return dict(total_count=len(self.jobs), jobs=self.jobs)
        self.fail(path)

    def verify(self, tree=TREE, now=NOW):
        return module["verified_run"](self.kind, REPO, TIP, BASE, tree, self.get, now)

    def test_only_verified_tree_and_current_runner_set(self):
        for kind in ("ci", "peri-sandbox"):
            self.prepare(kind)
            self.assertEqual(self.verify(), 12)
            self.assertIsNone(self.verify(tree=HEAD))
            self.assertIsNone(self.verify(now=NOW + timedelta(days=1)))
            self.jobs[0]["labels"] = ["other-os"]
            self.assertIsNone(self.verify())

    def test_missing_or_skipped_steps_and_incomplete_jobs(self):
        for kind in ("ci", "peri-sandbox"):
            for change in (dict(steps=[]), dict(steps=[dict(name=f"Validated input PR 7 tree {TREE}",
                                                            conclusion="skipped")]),
                           dict(head_sha=BASE), dict(conclusion="cancelled")):
                self.prepare(kind)
                self.jobs[0].update(change)
                self.assertIsNone(self.verify())
            self.prepare(kind)
            self.jobs.pop()
            self.assertIsNone(self.verify())

    def test_wrong_pr_or_source(self):
        self.pr["number"] = 8
        self.assertIsNone(self.verify())
        self.pr["number"] = 7
        self.pr["head"]["repo"]["full_name"] = "fork/peri"
        self.assertIsNone(self.verify())
        self.pr["head"]["repo"]["full_name"] = REPO
        self.pr["merge_commit_sha"] = BASE
        self.assertIsNone(self.verify())

    def test_latest_attempt_and_workflow_only(self):
        for update in (dict(conclusion="failure"), dict(status="queued"), dict(event="push"),
                       dict(head_sha=BASE), dict(head_branch="other"),
                       dict(updated_at=(NOW + timedelta(minutes=1)).isoformat())):
            self.runs = [self.run, dict(self.run, run_number=10, **update)]
            self.assertIsNone(self.verify())
        self.run["path"] = ".github/workflows/other.yml"
        self.assertIsNone(self.verify())

    def test_multiple_parents_and_multi_commit_push(self):
        for parents in (f"{BASE} {HEAD}", HEAD, ""):
            with patch("subprocess.check_output", return_value=f"{TIP} {parents} {TREE}"):
                self.assertIsNone(module["push_run"]("ci", REPO, TIP, BASE, self.fail))


if __name__ == "__main__":
    unittest.main()
