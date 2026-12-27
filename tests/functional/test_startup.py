"""The server binary refuses a DATABASE_URL it can't use before connecting,
and says why without printing the URL (invariant 5)."""

from __future__ import annotations

import json
import os
import subprocess
import time
from pathlib import Path

import httpx
import pytest

from conftest import (
    LOCAL_CLIENT_KEY,
    ROOT,
    SERVER_BIN,
    Backing,
    MockIdp,
    Server,
    _free_port,
    _start_server,
    _stop,
)

PASSWORD = "startup-canary-pw"
POOLED = (
    f"postgres://app:{PASSWORD}@ep-cool-name-123456-pooler.us-east-2.aws.neon.tech"
    "/neondb?sslmode=verify-full"
)
CHANNEL_BINDING = (
    f"postgres://app:{PASSWORD}@127.0.0.1:1/neondb?sslmode=require&channel_binding=require"
)


def run(
    command: str, database_url: str, cwd: Path, **extra: str
) -> subprocess.CompletedProcess[str]:
    env = {
        "PATH": os.environ["PATH"],
        "HOME": os.environ.get("HOME", "/tmp"),
        "APP_ENV": "development",
        "AUTH_MODE": "dev",
        "BLOB_BACKEND": "memory",
        "BIND_ADDR": "127.0.0.1:0",
        "DATABASE_URL": database_url,
        **extra,
    }
    # From a scratch directory, so the repo's .env can't leak in.
    return subprocess.run(
        [str(SERVER_BIN), command],
        env=env,
        cwd=cwd,
        capture_output=True,
        text=True,
        timeout=30,
    )


def assert_value_free(output: str, url: str) -> None:
    assert url not in output, output
    assert PASSWORD not in output, output
    assert "postgres://" not in output, output


@pytest.mark.parametrize("command", ["migrate", "serve"])
def test_migrations_refuse_the_neon_pooled_url(
    backing: Backing, tmp_path: Path, command: str
) -> None:
    # `serve` migrates first unless RUN_MIGRATIONS=false.
    result = run(command, POOLED, tmp_path)
    output = result.stdout + result.stderr
    assert result.returncode != 0, output
    assert "migrations need a direct connection" in output, output
    # Not even the matched host label: it is text from the URL.
    assert "ep-cool-name" not in output, output
    assert_value_free(output, POOLED)


def test_channel_binding_is_refused_by_name(backing: Backing, tmp_path: Path) -> None:
    result = run("serve", CHANNEL_BINDING, tmp_path)
    output = result.stdout + result.stderr
    assert result.returncode != 0, output
    assert "unsupported query parameters: `channel_binding`" in output, output
    assert_value_free(output, CHANNEL_BINDING)


def test_an_unusable_client_key_is_refused_by_name(backing: Backing, tmp_path: Path) -> None:
    pem = LOCAL_CLIENT_KEY.read_text()
    body = pem.splitlines()[1]
    production = {
        "APP_ENV": "production",
        "AUTH_MODE": "oidc",
        "PARCEL_CONTENT_SIGNING_KEY": "startup-signing-key-0123456789abcdef",
    }
    for key, why in [
        (body, "not one complete PEM block"),
        (pem, "the committed local key"),  # public, so never in production
    ]:
        env = {**production, "AUTH_SLAUTH_CLIENT_KEY": key}
        result = run("serve", CHANNEL_BINDING, tmp_path, **env)
        output = result.stdout + result.stderr
        assert result.returncode != 0, output
        assert "AUTH_SLAUTH_CLIENT_KEY" in output and why in output, output
        assert body not in output, output


def test_a_server_no_command_line_can_sign_in_to_says_so(
    idp: MockIdp, server: Server, backing: Backing, tmp_path: Path
) -> None:
    """Once, as it starts, which it still does: the web works without."""
    says_so = "no command line can sign in to this server"
    off = {"AUTH_TEST_CLI_CLIENT_ID": "", "AUTH_TEST_CLI_AUDIENCE": ""}
    # An older release's setting may still be there; nobody reads it.
    gone = {"PARCEL_TOKEN_LOGIN_MAX_AGE_DAYS": "a month"}
    without = _start_server(idp, backing.database_url, backing.bucket, tmp_path, {**off, **gone})
    _stop(without)
    [line] = [l for l in without.log_path.read_text().splitlines() if says_so in l]
    assert "WARN" in line and "AUTH_<ID>_CLI_CLIENT_ID" in line, line

    assert says_so not in server.log_path.read_text(), "one provider with a command line will do"
    # With a fixed user there is nothing to sign in to.
    dev = run("serve", CHANNEL_BINDING, tmp_path)
    assert "starting parcel" in dev.stdout + dev.stderr
    assert says_so not in dev.stdout + dev.stderr


def test_version_reports_this_checkout(server) -> None:
    """The functional build is `cargo build` of this checkout with no
    PARCEL_VERSION, so it reports `dev` and the checkout's HEAD (build.rs
    reruns when HEAD moves). Values forced through the environment are
    compared as given instead."""
    response = httpx.get(f"{server.app_url}/version", timeout=10)
    assert response.status_code == 200
    assert response.headers["cache-control"] == "no-store"
    body = response.json()
    assert body["name"] == "parcel"
    assert body["version"] == ((os.environ.get("PARCEL_VERSION") or "").strip() or "dev")
    forced = (os.environ.get("PARCEL_COMMIT") or "").strip()
    if forced:
        assert body["commit"] == forced
    else:
        head = subprocess.run(
            ["git", "rev-parse", "HEAD"], cwd=ROOT, capture_output=True, text=True
        )
        assert body["commit"] == (head.stdout.strip() if head.returncode == 0 else "unknown")


def test_cloud_format_gives_every_line_a_severity(backing: Backing, tmp_path: Path) -> None:
    """`LOG_FORMAT=cloud`, as the Cloud Run manifests set it, on a server whose
    database doesn't exist: a 503 from /health/ready logs the SQLSTATE at
    WARNING and the failed response at ERROR."""
    port = _free_port()
    app = f"http://localhost:{port}"
    env = {
        "PATH": os.environ["PATH"],
        "HOME": os.environ.get("HOME", "/tmp"),
        "APP_ENV": "development",
        "AUTH_MODE": "dev",
        "LOG_FORMAT": "cloud",
        "RUST_LOG": "debug",
        "RUN_MIGRATIONS": "false",
        "BLOB_BACKEND": "memory",
        "BIND_ADDR": f"127.0.0.1:{port}",
        "PARCEL_APP_ORIGIN": app,
        "PARCEL_CONTENT_ORIGIN": f"http://127.0.0.1:{port}",
        "DATABASE_URL": backing.database_url.rsplit("/", 1)[0] + "/no_such_database",
    }
    log_path = tmp_path / "server.log"
    with open(log_path, "w") as log:
        process = subprocess.Popen(
            [str(SERVER_BIN), "serve"], env=env, cwd=tmp_path, stdout=log, stderr=subprocess.STDOUT
        )
    try:
        deadline = time.time() + 20
        while True:
            assert process.poll() is None, log_path.read_text()
            try:
                httpx.get(f"{app}/health/live", timeout=2)
                break
            except httpx.HTTPError:
                assert time.time() < deadline, log_path.read_text()
                time.sleep(0.1)
        ready = httpx.get(f"{app}/health/ready", timeout=20, headers={"x-request-id": "ready-1"})
        assert ready.status_code == 503
        httpx.get(f"http://127.0.0.1:{port}/v/capability-canary/index.html", timeout=20)
    finally:
        process.terminate()
        process.wait(timeout=10)

    text = log_path.read_text()
    lines = [json.loads(line) for line in text.splitlines()]
    assert {line["severity"] for line in lines} == {"DEBUG", "INFO", "WARNING", "ERROR"}
    assert all("level" not in line and "message" in line for line in lines)

    of_ready = [line for line in lines if line.get("requestId") == "ready-1"]
    [warning] = [line for line in of_ready if line["severity"] == "WARNING"]
    assert "SQLSTATE 3D000" in warning["error"], warning
    [error] = [line for line in of_ready if line["severity"] == "ERROR"]
    assert error["message"] == "response failed"

    # The method and path are on the request's line, the capability never.
    done = [line for line in lines if line["message"] == "finished processing request"]
    assert ("GET", "/health/ready", 503) in [(d["method"], d["path"], d["status"]) for d in done]
    assert "/v/<token>/index.html" in [d["path"] for d in done]
    assert "capability-canary" not in text
