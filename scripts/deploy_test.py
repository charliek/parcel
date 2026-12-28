"""Tests for deploy/deploy.sh's arguments and for how deploy.yml passes them.

    python3 -m unittest scripts/deploy_test.py

deploy.sh runs for real against fake `gcloud` and `curl` commands that only
record their arguments (and fail the call that $FAIL_ON begins), so nothing here
reaches Google Cloud.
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
case "$*" in
  *"images describe"*) echo sha256:feed ;;
  "run services replace "*) cp "$4" "$FAKE_LOG.service.yaml" ;;
esac
case "$*" in
  "${FAIL_ON:-nothing fails}"*) exit 1 ;;
esac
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
    "v２０２６.12.22",
    f"{TAG}.²",
]

# A locale whose [0-9] matches digits that aren't ASCII (Ubuntu's C.UTF-8 doesn't).
WIDE_LOCALE = "en_US.utf8"
WIDE_PROBE = '[[ "²" =~ ^[0-9]$ ]]'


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

    def run_workflow_step(self, tag, **more):
        """Run the step as Actions does: expressions in `run` are pasted in first."""
        inputs = {"environment": "production", "image_tag": tag}
        script, env = self.workflow_step()
        for name, value in inputs.items():
            script = script.replace("${{ inputs.%s }}" % name, value)
        script = script.replace("deploy/deploy.sh", str(ROOT / "deploy/deploy.sh"))
        return self.run_in_tmp(
            ["bash", "-e", "-c", script],
            **{var: inputs[name] for var, name in env.items()},
            **more,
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

    def test_a_failed_migrate_job_ends_the_deploy_before_the_service(self):
        """The serving revision then goes on, on a database the job may have
        changed or not: the script has to wait for the job, and to stop."""
        before = [
            "gcloud artifacts docker images describe ",
            "gcloud run jobs replace ",
            "gcloud run jobs execute parcel-migrate ",
        ]
        service = [
            "gcloud run services replace ",
            "gcloud run services add-iam-policy-binding parcel ",
            "curl ",
            "curl ",
        ]
        script = [str(ROOT / "deploy/deploy.sh"), "production", TAG]
        for fail_on, expected in (
            ("", before + service),
            ("run jobs replace", before[:2]),
            ("run jobs execute", before),
        ):
            for how in ("script", "workflow"):
                with self.subTest(fail_on=fail_on, how=how):
                    self.log.unlink(missing_ok=True)
                    if how == "script":
                        ran = self.run_in_tmp(script, FAIL_ON=fail_on)
                    else:
                        ran = self.run_workflow_step(TAG, FAIL_ON=fail_on)
                    calls = self.calls().splitlines()
                    self.assertEqual(len(calls), len(expected), calls)
                    for call, start in zip(calls, expected):
                        self.assertTrue(call.startswith(start), calls)
                        if start == before[2]:
                            self.assertIn("--wait", call.split())
                    self.assertEqual(ran.returncode == 0, not fail_on, ran.stderr)

    def test_the_slauth_client_key_is_a_numbered_secret_version(self):
        for name, prefix in (("production", "prod"), ("staging", "staging")):
            with self.subTest(environment=name):
                rendered = Path(f"{self.log}.service.yaml")
                rendered.unlink(missing_ok=True)
                script = str(ROOT / "deploy/deploy.sh")
                ran = self.run_in_tmp([script, name, TAG])
                self.assertEqual(ran.returncode, 0, ran.stderr)
                self.assertRegex(
                    rendered.read_text(),
                    r"- name: AUTH_SLAUTH_CLIENT_KEY\n"
                    r" +valueFrom:\n"
                    r" +secretKeyRef:\n"
                    rf" +name: {prefix}-parcel-slauth-client-key\n"
                    r' +key: "[1-9][0-9]*"\n',
                )

    def test_only_productions_parcels_are_shown_in_falconer(self):
        for name, origins in (
            ("production", "https://falconer.stridelabs.ai"),
            ("staging", ""),
        ):
            with self.subTest(environment=name):
                rendered = Path(f"{self.log}.service.yaml")
                rendered.unlink(missing_ok=True)
                script = str(ROOT / "deploy/deploy.sh")
                ran = self.run_in_tmp([script, name, TAG])
                self.assertEqual(ran.returncode, 0, ran.stderr)
                found = re.findall(
                    r"- name: PARCEL_EMBED_ORIGINS\n +value: (.*)\n",
                    rendered.read_text(),
                )
                self.assertEqual(found, [f'"{origins}"'])

    def test_the_script_refuses_anything_else_before_calling_gcloud(self):
        for tag in NOT_TAGS:
            with self.subTest(tag=tag):
                script = str(ROOT / "deploy/deploy.sh")
                self.assert_refused(self.run_in_tmp([script, "production", tag]))

    def test_the_script_takes_only_ascii_digits_in_any_locale(self):
        wide = {"LC_ALL": WIDE_LOCALE}
        if self.run_in_tmp(["bash", "-c", WIDE_PROBE], **wide).returncode != 0:
            self.skipTest(f"{WIDE_LOCALE} isn't installed here")
        script = str(ROOT / "deploy/deploy.sh")
        for tag in ("v２０２６.12.22", f"{TAG}.²"):
            with self.subTest(tag=tag):
                self.assert_refused(
                    self.run_in_tmp([script, "production", tag], **wide)
                )
        ran = self.run_in_tmp([script, "production", TAG], **wide)
        self.assertEqual(ran.returncode, 0, ran.stderr)

    def test_a_refusal_does_not_repeat_the_argument(self):
        script = str(ROOT / "deploy/deploy.sh")
        for args in (["bad\nCANARY", TAG], ["production", "bad\nCANARY"]):
            with self.subTest(args=args):
                ran = self.run_in_tmp([script, *args])
                self.assert_refused(ran)
                self.assertNotIn("CANARY", ran.stdout + ran.stderr)
                self.assertEqual(len(ran.stderr.splitlines()), 1, ran.stderr)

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
