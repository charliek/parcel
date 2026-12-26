"""The released CLIs (``LEGACY_CLI_TAGS``, built from their tags) against this
server: they still sign in through parcel's own device flow, and hold a ``pcl_``
token. With slugged, tagged and archived parcels present, every response they
read must still parse, and every URL they build must still work."""

from __future__ import annotations

import json
import re
import subprocess
import time
from pathlib import Path

import pytest

from conftest import LEGACY_CLI_TAGS, Browser, Cli, Server
from test_api import publish

OLDEST, *NEWEST = LEGACY_CLI_TAGS


def released_at(*tags: str):
    """Run a test with the CLI of each tag. The first run builds them (cached
    afterwards): allow for a cold build."""

    def mark(test):
        return pytest.mark.timeout(1200)(
            pytest.mark.parametrize("legacy_cli", tags, indirect=True)(test)
        )

    return mark


def page(title: str) -> str:
    return f"<!doctype html><title>{title}</title><h1>{title}</h1>"


@released_at(OLDEST)
def test_the_released_cli_still_works(
    legacy_cli: Cli,
    server: Server,
    owner: Browser,
    old_token: str,
    stranger: Browser,
    tmp_path: Path,
):
    version = legacy_cli.run("--version").stdout
    assert OLDEST.removeprefix("v") in version, version

    # What a current client leaves on the server: a slug, tags, a source,
    # an archived parcel, and a slugged, tagged parcel someone shared.
    slugged = publish(
        owner,
        {"index.html": page("Slugged plan")},
        {
            "slug": "legacy/plan",
            "tags": ["kind:plan", "project:legacy"],
            "source": {"repo": "https://github.com/o/r.git", "client": "parcel-cli/9.9.9"},
        },
    )
    assert slugged.status_code == 201, slugged.text
    slugged = slugged.json()["parcel"]
    pid = slugged["id"]
    assert slugged["canonical_url"].endswith("/legacy/plan")
    archived = publish(owner, {"index.html": page("Put away")}, {"tags": ["old"]}).json()["parcel"]
    assert owner.patch(f"/api/v1/parcels/{archived['id']}", json={"archived": True}).status_code == 200
    theirs = publish(
        stranger, {"index.html": page("Shared with me")}, {"slug": "theirs", "tags": ["x"]}
    ).json()["parcel"]
    shared = stranger.put(
        f"/api/v1/parcels/{theirs['id']}/shares/{owner.email}", json={"role": "viewer"}
    )
    assert shared.status_code == 200, shared.text

    # list: the table and the JSON both read the flattened items.
    table = legacy_cli.run("list", token=old_token).stdout
    assert "Slugged plan" in table and "Put away" not in table, table
    listed = legacy_cli.json("list", token=old_token)
    assert [p["id"] for p in listed["parcels"]] == [pid]
    assert listed["parcels"][0]["url"] == f"{server.app_url}/p/{pid}"
    # -q is full text now (the slug and tags match too); the table still reads it.
    assert "Slugged plan" in legacy_cli.run("list", "-q", "legacy", token=old_token).stdout
    # A relaxed list (no parcel has both words) parses too: the table shows
    # it without the notice, and --json passes `relaxed` through.
    assert owner.get("/api/v1/parcels", params={"q": "slugged nowhere"}).json()["relaxed"] is True
    relaxed = legacy_cli.run("list", "-q", "slugged nowhere", token=old_token)
    assert "Slugged plan" in relaxed.stdout and "No exact matches" not in relaxed.stderr, relaxed
    relaxed = legacy_cli.json("list", "-q", "slugged nowhere", token=old_token)
    assert relaxed["relaxed"] is True and [p["id"] for p in relaxed["parcels"]] == [pid]
    # list --shared: the legacy endpoint, unchanged.
    shared_table = legacy_cli.run("list", "--shared", token=old_token).stdout
    assert "Shared with me" in shared_table, shared_table
    assert [p["parcel"]["id"] for p in legacy_cli.json("list", "--shared", token=old_token)["parcels"]] == [
        theirs["id"]
    ]

    # info, by id and by URL, with and without a version.
    info = legacy_cli.run("info", pid, token=old_token).stdout
    assert "Slugged plan" in info and f"/p/{pid}" in info, info
    assert legacy_cli.json("info", pid, token=old_token)["parcel"]["id"] == pid
    pinned = legacy_cli.run("info", f"{server.app_url}/p/{pid}/v/1", token=old_token).stdout
    assert "index.html" in pinned, pinned
    assert "index.html" in legacy_cli.run("info", pid, "--version", "1", token=old_token).stdout

    # open prints the /p/<id> URL it builds (and appends /v/<n> to).
    assert legacy_cli.run("open", pid, token=old_token).stdout.strip() == f"{server.app_url}/p/{pid}"
    opened = legacy_cli.run("open", f"{server.app_url}/p/{pid}/v/1", token=old_token).stdout
    assert opened.strip() == f"{server.app_url}/p/{pid}/v/1"

    # cat reads the source.
    assert legacy_cli.run("cat", pid, token=old_token).stdout == page("Slugged plan")

    # publish --parcel versions the slugged parcel and the archived one.
    site = tmp_path / "site"
    site.mkdir()
    (site / "index.html").write_text(page("Second version"))
    out = legacy_cli.json("publish", str(site), "--parcel", pid, token=old_token)
    assert out["parcel"]["id"] == pid and out["version"]["version"] == 2
    after = owner.get(f"/api/v1/parcels/{pid}").json()
    assert after["parcel"]["slug"] == "legacy/plan"
    assert after["parcel"]["tags"] == ["kind:plan", "project:legacy"]
    assert after["versions"][0]["version"] == 2
    assert "source" not in after["versions"][0], "the released CLI sends none"
    assert after["versions"][1]["source"]["repo"] == "github.com/o/r"
    out = legacy_cli.json("publish", str(site), "--parcel", archived["id"], token=old_token)
    assert out["version"]["version"] == 2
    revived = owner.get(f"/api/v1/parcels/{archived['id']}").json()["parcel"]
    assert revived["archived_at"] is None, "a new version un-archives"
    assert legacy_cli.run("cat", f"{server.app_url}/p/{pid}/v/1", token=old_token).stdout == page(
        "Slugged plan"
    )
    # Its JSON output is the server's body: the new fields ride along.
    assert json.dumps(out).count("canonical_url") == 1


@released_at(*NEWEST)
def test_the_newest_released_clis_still_work(
    request: pytest.FixtureRequest,
    legacy_cli: Cli,
    owner: Browser,
    old_token: str,
    stranger: Browser,
    tmp_path: Path,
):
    tag = request.node.callspec.params["legacy_cli"]
    version = legacy_cli.run("--version").stdout
    assert tag.removeprefix("v") in version, version
    assert legacy_cli.json("whoami", token=old_token)["email"] == owner.email

    site = tmp_path / "site"
    site.mkdir()
    (site / "index.html").write_text(page("Quarterly numbers"))
    made = legacy_cli.json(
        "publish", str(site), "--slug", "legacy/numbers", "--tag", "kind:report", token=old_token
    )["parcel"]
    pid = made["id"]
    assert made["canonical_url"].endswith("/legacy/numbers")
    assert "Quarterly numbers" in legacy_cli.run("list", token=old_token).stdout
    assert "Quarterly numbers" in legacy_cli.run("info", pid, token=old_token).stdout
    assert legacy_cli.run("cat", "legacy/numbers", token=old_token).stdout == page(
        "Quarterly numbers"
    )
    opened = legacy_cli.run("open", pid, token=old_token).stdout.strip()
    assert opened == made["canonical_url"]

    legacy_cli.run("share", pid, stranger.email, "--role", "commenter", token=old_token)
    asked = stranger.post(f"/api/v1/parcels/{pid}/comments", json={"body": "Which quarter?"})
    assert asked.status_code == 201, asked.text
    assert "Which quarter?" in legacy_cli.run("comments", "list", pid, token=old_token).stdout
    legacy_cli.run("data", "set", pid, "votes", "a", "1", token=old_token)
    assert legacy_cli.json("data", "get", pid, "votes", "a", token=old_token)["value"] == 1

    assert legacy_cli.run("info", pid, check=False).returncode == 4, "signed out"
    legacy_cli.run("delete", pid, "--yes", token=old_token)
    assert owner.get(f"/api/v1/parcels/{pid}").status_code == 404


def device_login(cli: Cli, server: Server, approver: Browser) -> None:
    """Run a released CLI's `parcel login` and approve its code the way the web
    app does: from the approver's signed-in browser."""
    process = subprocess.Popen(
        [str(cli.binary), "login", "--no-browser"],
        env=cli.env(None),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    code = None
    assert process.stderr is not None
    deadline = time.time() + 20
    seen = ""
    while code is None and time.time() < deadline:
        line = process.stderr.readline()
        seen += line
        if match := re.search(r"confirm the code ([A-Z]{4}-[A-Z]{4})", line):
            code = match.group(1)
    assert code, f"no device code printed:\n{seen}"
    url = f"{server.app_url}/device?code={code}"
    while url not in seen and time.time() < deadline:
        seen += process.stderr.readline()
    assert url in seen, seen
    assert approver.get(f"/api/v1/cli/device/{code}").json()["user_code"] == code
    assert approver.post(f"/api/v1/cli/device/{code}/approve").status_code == 204
    stdout, stderr = process.communicate(timeout=30)
    assert process.returncode == 0, stderr
    assert "Logged in" in stdout + stderr


@released_at(*LEGACY_CLI_TAGS)
def test_a_released_cli_still_signs_in_and_out(legacy_cli: Cli, server: Server, people):
    person = people("Lee Legacy")
    device_login(legacy_cli, server, person)
    assert legacy_cli.json("whoami")["email"] == person.email
    held = person.get("/api/v1/tokens").json()["tokens"]
    assert [t["created_via"] for t in held] == ["device"]
    legacy_cli.run("logout")
    assert legacy_cli.run("whoami", check=False).returncode == 3
    assert person.get("/api/v1/tokens").json()["tokens"] == []
