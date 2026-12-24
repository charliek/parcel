"""Tests for deploy/deploy.sh's arguments and for how deploy.yml passes them.

    python3 -m unittest scripts/deploy_test.py

deploy.sh runs for real against fake `gcloud` and `curl` commands that only
record their arguments, so nothing here reaches Google Cloud.
"""

import os
import re
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/deploy.yml"
TAG = "v2026.12.22"

FAKE = """#!/bin/sh
printf '%s\\n' "$(basename "$0") $*" >> "$FAKE_LOG"
case "$*" in *"images describe"*) echo sha256:feed ;; esac
"""

NOT_TAGS = [
    "",
    "latest",
    "main",
    "0.2.3",
    "v0.2.3",
    "--help",
    f"x{TAG}",
    f"{TAG}-rc1",
    f"{TAG}.",
    f"{TAG} ",
    f"{TAG}\n",
    f"{TAG}\nv2026.12.19",
    f"{TAG}@sha256:feed",
    f'{TAG}"; touch MARKER; "',
    f"{TAG}$(touch MARKER)",
    f"{TAG}`touch MARKER`",
]


class DeployTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.log = self.tmp / "calls.log"
        fakes = self.tmp / "bin"
        fakes.mkdir()
        for name in ("gcloud", "curl"):
            fake = fakes / name
            fake.write_text(FAKE)
            fake.chmod(fake.stat().st_mode | stat.S_IXUSR)
        self.env = {
            "PATH": f"{fakes}{os.pathsep}{os.environ['PATH']}",
            "FAKE_LOG": str(self.log),
        }

    def run_in_tmp(self, argv, **env):
        return subprocess.run(
            argv,
            cwd=self.tmp,
            env=self.env | env,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )

    def calls(self):
        return self.log.read_text() if self.log.exists() else ""

    def assert_refused(self, ran):
        self.assertNotEqual(ran.returncode, 0, ran.stdout + ran.stderr)
        self.assertEqual(self.calls(), "")
        self.assertFalse((self.tmp / "MARKER").exists())

    def workflow_step(self):
        """deploy.yml's Deploy step: its `run` line and the inputs its `env` maps."""
        step = WORKFLOW.read_text().split("- name: Deploy\n", 1)[1]
        script = re.search(r"(?m)^ +run: (.+)$", step).group(1)
        env = dict(re.findall(r"(?m)^ +(\w+): \$\{\{ inputs\.(\w+) \}\}$", step))
        return script, env

    def run_workflow_step(self, tag):
        """Run the step as Actions does: expressions in `run` are pasted in first."""
        inputs = {"environment": "production", "image_tag": tag}
        script, env = self.workflow_step()
        for name, value in inputs.items():
            script = script.replace("${{ inputs.%s }}" % name, value)
        script = script.replace("deploy/deploy.sh", str(ROOT / "deploy/deploy.sh"))
        return self.run_in_tmp(
            ["bash", "-e", "-c", script],
            **{var: inputs[name] for var, name in env.items()},
        )

    def test_a_release_tag_deploys(self):
        for tag in (TAG, f"{TAG}.2", f"{TAG}.10"):
            for how in ("script", "workflow"):
                with self.subTest(tag=tag, how=how):
                    self.log.unlink(missing_ok=True)
                    if how == "script":
                        script = str(ROOT / "deploy/deploy.sh")
                        ran = self.run_in_tmp([script, "production", tag])
                    else:
                        ran = self.run_workflow_step(tag)
                    self.assertEqual(ran.returncode, 0, ran.stderr)
                    self.assertIn(f"/stridelabs/parcel:{tag} ", self.calls())
                    self.assertIn("gcloud run services replace", self.calls())

    def test_the_script_refuses_anything_else_before_calling_gcloud(self):
        for tag in NOT_TAGS:
            with self.subTest(tag=tag):
                script = str(ROOT / "deploy/deploy.sh")
                self.assert_refused(self.run_in_tmp([script, "production", tag]))

    def test_the_workflow_passes_the_tag_as_data(self):
        for tag in NOT_TAGS:
            with self.subTest(tag=tag):
                self.assert_refused(self.run_workflow_step(tag))

    def test_no_workflow_pastes_an_input_into_a_script(self):
        for path in sorted((ROOT / ".github/workflows").glob("*.yml")):
            block = None  # the indent of the `run: |` being read
            for number, line in enumerate(path.read_text().splitlines(), 1):
                indent = len(line) - len(line.lstrip())
                if block is not None and line.strip() and indent <= block:
                    block = None
                run = re.match(r"^( *(?:- )?)run:(.*)$", line)
                if run:
                    block = len(run.group(1))
                if block is not None:
                    self.assertNotRegex(
                        line,
                        r"\$\{\{[^}]*\b(inputs|github\.event)\b",
                        f"{path.name}:{number}",
                    )


if __name__ == "__main__":
    unittest.main()
