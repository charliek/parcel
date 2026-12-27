"""The released CLIs from before the sign-in at a provider (``LEGACY_CLI_TAGS``,
built from their tags) against this server: it can only tell them to update."""

from __future__ import annotations

from pathlib import Path

import pytest

from conftest import LEGACY_CLI_TAGS, OLD_TOKEN, Cli

UPDATE = (
    "this parcel is too old to sign in to this server: update it (brew, apt or pacman), then "
    "run parcel login to sign in again (and unset PARCEL_TOKEN if you set it)"
)


# The first run builds each CLI (cached afterwards): allow for a cold build.
@pytest.mark.timeout(1200)
@pytest.mark.parametrize("legacy_cli", LEGACY_CLI_TAGS, indirect=True)
def test_a_released_cli_says_to_update(
    request: pytest.FixtureRequest, legacy_cli: Cli, tmp_path: Path
):
    tag = request.node.callspec.params["legacy_cli"]
    version = legacy_cli.run("--version").stdout
    assert tag.removeprefix("v") in version, version

    def says_to_update(*args: str, before: str = "", token: str | None = None) -> None:
        """The server's text, once and with no hint of the CLI's own; exit 3."""
        said = legacy_cli.run(*args, token=token, check=False)
        assert said.returncode == 3, (args, said)
        *progress, error = said.stderr.splitlines()
        assert error == f"error: {before}{UPDATE}", args
        assert all(line.startswith("Uploading ") for line in progress), progress
        assert said.stdout == ""

    page = tmp_path / "page.html"
    page.write_text("<title>Late</title>")
    commands = [
        ("whoami",),
        ("list",),
        ("list", "--json"),
        ("info", "abcdefghijkm"),  # signed out it would be "not found", exit 4
        ("publish", str(page)),
        ("delete", "abcdefghijkm", "--yes"),
    ]
    # With what its `parcel login` left on this machine…
    config = legacy_cli.home / ".config" / "parcel" / "config.toml"
    config.parent.mkdir(parents=True)
    saved = f'[profiles.default]\nserver = "{legacy_cli.server.app_url}"\ntoken = "{OLD_TOKEN}"\n'
    config.write_text(saved)
    config.chmod(0o600)
    for command in commands:
        says_to_update(*command)
    # …or in the environment of a script…
    says_to_update("whoami", token=OLD_TOKEN)
    # …and when it tries to sign in again, which leaves what it had.
    says_to_update("login", "--no-browser", before="starting the device login: ")
    assert config.read_text() == saved

    log = legacy_cli.server.log_path.read_text()
    assert OLD_TOKEN not in log and OLD_TOKEN[:12] not in log
