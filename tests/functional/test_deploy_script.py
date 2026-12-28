"""deploy/deploy.sh against a stand-in ``gcloud``: which commands it runs, and
that a failed migrate job ends the deploy before the service is touched."""

from __future__ import annotations

import subprocess
from pathlib import Path

import pytest

from conftest import ROOT

#: Notes each call's words, answers the digest lookup, and fails the call that
#: ``FAIL_ON`` begins. ``curl`` is stood in for too: the script ends by asking
#: the real domains for their health.
GCLOUD = """#!/bin/sh
echo "gcloud $*" >>"$CALLS"
case "$*" in
  "artifacts docker images describe"*) echo sha256:0000 ;;
esac
case "$*" in
  "$FAIL_ON"*) echo "ERROR: (gcloud) stand-in failure" >&2; exit 1 ;;
esac
"""
CURL = """#!/bin/sh
echo "curl" >>"$CALLS"
printf 200
"""

DIGEST = "gcloud artifacts docker images describe"
JOB = "gcloud run jobs replace"
MIGRATE = "gcloud run jobs execute parcel-migrate"
SERVICE = "gcloud run services replace"
PUBLIC = "gcloud run services add-iam-policy-binding parcel"
ALL = [DIGEST, JOB, MIGRATE, SERVICE, PUBLIC, "curl", "curl"]


def deploy(tmp_path: Path, fail_on: str) -> tuple[int, list[str]]:
    """The script's exit code and its calls, in order."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    for name, text in {"gcloud": GCLOUD, "curl": CURL}.items():
        (bin_dir / name).write_text(text)
        (bin_dir / name).chmod(0o755)
    calls = tmp_path / "calls"
    calls.touch()
    done = subprocess.run(
        [str(ROOT / "deploy" / "deploy.sh"), "production", "v2026.12.28"],
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "HOME": str(tmp_path),
            "CALLS": str(calls),
            "FAIL_ON": fail_on,
        },
        cwd=tmp_path,
        capture_output=True,
        text=True,
        timeout=30,
    )
    return done.returncode, calls.read_text().splitlines()


@pytest.mark.parametrize(
    ("fail_on", "expected"),
    [
        ("nothing fails", ALL),
        ("run jobs replace", [DIGEST, JOB]),
        ("run jobs execute", [DIGEST, JOB, MIGRATE]),
    ],
)
def test_a_failed_migrate_job_ends_the_deploy_before_the_service(
    tmp_path: Path, fail_on: str, expected: list[str]
) -> None:
    code, calls = deploy(tmp_path, fail_on)
    assert [e for e, c in zip(expected, calls) if c.startswith(e)] == expected, calls
    assert len(calls) == len(expected), calls
    assert (code == 0) == (expected == ALL)
    # The script waits for the job to end; without that a failure comes too late.
    assert all("--wait" in c.split() for c in calls if c.startswith(MIGRATE)), calls
