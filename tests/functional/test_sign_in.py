"""`parcel login` and the sign-in it keeps: the real CLI against the real server
and a provider that is as strict as slauth (:class:`conftest.MockIdp`).

The server here has two providers with a command-line client. At ``one``,
revoking ends that sign-in alone, as at slauth; at ``all`` it ends all the
person's, as at Keycloak."""

from __future__ import annotations

import hashlib
import json
import re
import subprocess
import time
from collections.abc import Iterator
from pathlib import Path

import httpx
import pytest

from conftest import (
    CLI_BIN,
    Backing,
    Cli,
    CliSignIn,
    MockIdp,
    Server,
    Tenant,
    _b64url,
    _start_server,
    _stop,
    query_of,
    stand_in_openers,
    unique_email,
)

#: A person's first sign-in may then be the command line's, as at slauth.
TRUSTED = {"AUTH_ONE_TRUST_EMAIL": "true", "AUTH_ALL_TRUST_EMAIL": "true"}
QUESTION = r"Use this account at \S+\? \[y/N\]"


@pytest.fixture(scope="module")
def two() -> Iterator[MockIdp]:
    def tenant(name: str, revokes_one: bool) -> Tenant:
        return Tenant(
            id=name,
            label=f"Provider {name}",
            client_id="parcel-web",
            names_resource=True,
            audience="parcel",
            cli_client_id="parcel-cli",
            revokes_one=revokes_one,
        )

    provider = MockIdp([tenant("one", True), tenant("all", False)])
    yield provider
    provider.close()


@pytest.fixture(scope="module")
def at_two(
    two: MockIdp, backing: Backing, tmp_path_factory: pytest.TempPathFactory
) -> Iterator[Server]:
    logs = tmp_path_factory.mktemp("two-providers")
    running = _start_server(two, backing.database_url, backing.bucket, logs, TRUSTED)
    yield running
    _stop(running)


@pytest.fixture
def cli(at_two: Server, tmp_path: Path) -> Cli:
    """In place of the suite's: at the server with two providers."""
    home = tmp_path / "home"
    home.mkdir()
    return Cli(server=at_two, home=home)


def stored(cli: Cli) -> dict:
    [file] = cli.credentials()
    return json.loads(file.read_text())


def age(cli: Cli) -> None:
    """Make the stored access token one that has run out."""
    [file] = cli.credentials()
    file.write_text(json.dumps({**stored(cli), "expires_at": 1_700_000_000}))


def refreshes(idp: MockIdp) -> int:
    return idp.cli_requests.count("token refresh_token")


def assert_still_renews(cli: Cli, email: str) -> None:
    """The stored sign-in is alive at its provider, not just on paper."""
    before = refreshes(cli.server.idp)
    age(cli)
    assert cli.json("whoami")["email"] == email
    assert refreshes(cli.server.idp) == before + 1


def sign_ins(idp: MockIdp, email: str) -> list[CliSignIn]:
    return [s for s in idp.cli_sign_ins if s.email == email]


def renew(tenant: Tenant, refresh_token: str) -> int:
    """The provider's own answer to a refresh token, asked without the CLI."""
    form = {"grant_type": "refresh_token", "refresh_token": refresh_token}
    answer = httpx.post(f"{tenant.issuer}/token", data={**form, "client_id": "parcel-cli"})
    return answer.status_code


def save_old_token(cli: Cli) -> Path:
    """Make ``config.toml`` one an older parcel left, with its token; returns its path."""
    config = cli.home / ".config" / "parcel" / "config.toml"
    server = cli.server.app_url
    config.write_text(f'[profiles.default]\nserver = "{server}"\ntoken = "pcl_old"\n')
    return config


def ok(result: subprocess.CompletedProcess[str]) -> subprocess.CompletedProcess[str]:
    assert result.returncode == 0, result.stderr
    return result


# ---------------------------------------------------------------- signing in


@pytest.mark.parametrize("provider", ["one", "all"])
@pytest.mark.parametrize("way", ["browser", "paste", "code"])
def test_each_way_ends_in_a_working_login(
    cli: Cli, two: MockIdp, tmp_path: Path, monkeypatch, way: str, provider: str
):
    email = unique_email("Wanda Way")
    named = ("--provider", provider)
    if way == "paste":
        done = ok(cli.login(email, *named))
        assert done.stdout == f"Logged in to {cli.server.app_url} as {email}\n"
    else:
        cli.bin_dir = tmp_path / "bin"
        opened = stand_in_openers(cli.bin_dir)
        if way == "browser":
            terminal = cli.at_a_terminal("login", *named, DISPLAY=":0")
            terminal.wait_for("Opening your browser")
            deadline = time.time() + 20
            while not opened.exists() or not opened.read_text().endswith("\n"):
                assert time.time() < deadline, terminal.screen
                time.sleep(0.05)
            page = httpx.get(two.browse(opened.read_text().strip(), email))
            assert page.status_code == 200
        else:
            monkeypatch.setattr(two.tenants[provider], "device", "on")
            terminal = cli.at_a_terminal("login", "--device", *named, DISPLAY=":0")
            code = terminal.wait_for(r"\b[A-Z]{4}-[A-Z]{4}\b")[0]
            assert f"{two.tenants[provider].issuer}/activate" in terminal.screen
            two.approve_code(code, email)
        terminal.wait_for(QUESTION)
        name = two._identity(provider, email)["name"]
        assert f"as {name} <{email}>. " in terminal.screen
        assert cli.credentials() == [], "nothing is stored before the answer"
        terminal.type("y")
        assert terminal.finish() == 0, terminal.screen
        assert opened.exists() == (way == "browser")
    assert cli.json("whoami")["email"] == email
    [file] = cli.credentials()
    assert (file.stat().st_mode & 0o777, file.parent.stat().st_mode & 0o777) == (0o600, 0o700)
    shown = cli.run("config", "show").stdout
    assert f"{email}, signed in at {two.tenants[provider].issuer}" in shown
    # It does what a person's own command line does, writes included.
    page = tmp_path / "page.html"
    page.write_text("<title>Mine</title>")
    pid = cli.json("publish", str(page))["parcel"]["id"]
    assert cli.run("cat", pid).stdout == page.read_text()
    assert_still_renews(cli, email)


@pytest.mark.parametrize("provider", ["one", "all"])
@pytest.mark.parametrize("how", ["no", "ctrl-c", "refused"])
def test_a_login_that_is_not_finished_changes_nothing(
    cli: Cli, at_two: Server, two: MockIdp, how: str, provider: str
):
    email = unique_email("Nora No")
    named = ("--provider", provider)
    ok(cli.login(email, *named))
    [file] = cli.credentials()
    # An older parcel's token, which only a good login takes away.
    config = save_old_token(cli)
    before = (file.read_bytes(), config.read_bytes())

    if how == "refused":
        disable = "UPDATE users SET disabled_at = {} WHERE email = '" + email + "'"
        at_two.sql(disable.format("now()"))
        done = cli.login(email, *named)
        at_two.sql(disable.format("NULL"))
        assert done.returncode == 1, done.stderr
        assert "did not take this sign-in" in done.stderr
        said = done.stderr
    else:
        terminal = cli.at_a_terminal("login", "--no-browser", *named)
        authorize = terminal.wait_for(r"http\S+/authorize\?\S+")[0]
        terminal.type(two.browse(authorize, email))
        terminal.wait_for(QUESTION)
        if how == "no":
            terminal.type("n")
        else:
            terminal.process.send_signal(2)
        assert terminal.finish() == 3, terminal.screen
        said = terminal.screen

    assert (file.read_bytes(), config.read_bytes()) == before
    first, second = sign_ins(two, email)
    assert not first.over
    # The new one is ended where that ends nothing else.
    assert second.over == (provider == "one")
    assert ("left to run out" in said) == (provider == "all"), said
    assert_still_renews(cli, email)

    ok(cli.login(email, *named))
    assert "pcl_old" not in config.read_text()


@pytest.mark.parametrize("new", ["one", "all"])
@pytest.mark.parametrize("old", ["one", "all"])
def test_a_new_login_ends_the_one_it_replaces(cli: Cli, two: MockIdp, old: str, new: str):
    """Where that ends no other, which the replaced one's own provider decides."""
    email = unique_email("Rita Replaced")
    ok(cli.login(email, "--provider", old))
    done = ok(cli.login(email, "--provider", new))
    first, second = sign_ins(two, email)
    assert (first.over, second.over) == (old == "one", False)
    left = f"replaces was not ended at {two.tenants[old].issuer}, "
    assert (left in done.stderr) == (old == "all"), done.stderr
    assert_still_renews(cli, email)


def test_a_server_that_leaves_the_resource_out_gets_no_token(
    backing: Backing, tmp_path: Path
):
    """A server that isn't Parcel's names Parcel's provider and client, and no
    resource: the provider would then give a token for Parcel. The command
    names the server it was pointed at, which the provider doesn't know."""
    tenant = Tenant(
        id="one",
        label="Provider one",
        client_id="parcel-web",
        audience="parcel",
        cli_client_id="parcel-cli",
        resources={"https://parcel.example/api"},
        device="on",
    )
    idp = MockIdp([tenant])
    server = _start_server(idp, backing.database_url, backing.bucket, tmp_path, TRUSTED)
    try:
        offered = httpx.get(f"{server.app_url}/api/v1/info").json()["auth"]["providers"]
        assert "resource" not in offered[0]["cli"]
        cli = Cli(server=server, home=tmp_path)
        terminal = cli.at_a_terminal("login", "--no-browser")
        authorize = terminal.wait_for(r"http\S+/authorize\?\S+")[0]
        assert query_of(authorize)["resource"] == f"{server.app_url}/api"
        answer = httpx.get(authorize + "&login_hint=" + unique_email("Vic"))
        assert (answer.status_code, answer.json()["error"]) == (400, "invalid_target")
        terminal.process.send_signal(2)
        terminal.finish()

        refused = cli.run("login", "--device", "--yes", check=False)
        assert refused.returncode == 1
        assert f"{server.app_url}/api (invalid_target)" in refused.stderr
        assert "this server's resource isn't registered there" in refused.stderr
        assert idp.cli_requests == ["device"], "and no second try"
        assert idp.cli_secrets == [], "nothing was issued"

        # Its provider knows it: the same server then works.
        tenant.resources.add(f"{server.app_url}/api")
        email = unique_email("Kim Known")
        ok(cli.login(email))
        assert cli.json("whoami")["email"] == email
    finally:
        _stop(server)
        idp.close()


def test_the_provider_is_named_when_there_are_several(cli: Cli, two: MockIdp):
    asked = len(two.cli_requests), len(two.authorize_requests)
    for extra in ((), ("--provider", "nope")):
        result = cli.run("login", "--no-browser", "--yes", *extra, check=False)
        assert result.returncode == 2, result.stderr
        assert "one (Provider one), all (Provider all)" in result.stderr
    assert (len(two.cli_requests), len(two.authorize_requests)) == asked


def test_a_provider_without_codes_for_this_client(cli: Cli, two: MockIdp, monkeypatch):
    monkeypatch.setattr(two.tenants["one"], "device", "refused")
    email = unique_email("Dee Vice")
    terminal = cli.at_a_terminal("login", "--provider", "one")  # no display here
    authorize = terminal.wait_for(r"http\S+/authorize\?\S+")[0]
    assert "this client may not sign in with a code" in terminal.screen
    terminal.type(two.browse(authorize, email))
    terminal.wait_for(QUESTION)
    terminal.type("y")
    assert terminal.finish() == 0, terminal.screen
    assert cli.json("whoami")["email"] == email


# ---------------------------------------------------------------- keeping it


def test_twenty_commands_at_once_refresh_once(cli: Cli, two: MockIdp):
    email = unique_email("Tess Twenty")
    ok(cli.login(email, "--provider", "one"))
    age(cli)
    before = refreshes(two)
    running = [
        subprocess.Popen(
            [str(CLI_BIN), "whoami", "--json"], env=cli.env(None), cwd=cli.home,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        for _ in range(20)
    ]
    answers = [(p.communicate(timeout=60), p.returncode) for p in running]
    assert [code for _, code in answers] == [0] * 20, answers
    assert {json.loads(out)["email"] for (out, _), _ in answers} == {email}
    assert refreshes(two) == before + 1
    assert_still_renews(cli, email)


def test_a_spent_refresh_token_ends_the_sign_in(cli: Cli, two: MockIdp, monkeypatch):
    """What the provider here does with reuse, which the test before this one
    leans on, and slauth's 30 seconds in which it forgives."""
    email = unique_email("Sue Spent")
    ok(cli.login(email, "--provider", "one"))
    [file] = cli.credentials()
    copy = file.read_text()

    def replay() -> subprocess.CompletedProcess[str]:
        file.write_text(copy)
        age(cli)
        return cli.run("whoami", check=False)

    monkeypatch.setattr(two.tenants["one"], "reuse_grace", 30)
    assert [replay().returncode, replay().returncode] == [0, 0]
    age(cli)
    assert cli.run("whoami", check=False).returncode == 0, "the newest one works"
    monkeypatch.setattr(two.tenants["one"], "reuse_grace", 0)
    ended = replay()
    assert ended.returncode == 3
    assert "has ended; run `parcel login`" in ended.stderr
    assert cli.credentials() == [], "the provider's word ends it"
    # The whole sign-in, and not only that token.
    [sign_in] = sign_ins(two, email)
    assert renew(two.tenants["one"], sign_in.current) == 400, "the newest one still works"


def test_the_login_outlives_a_servers_bad_days(
    two: MockIdp, backing: Backing, tmp_path: Path, monkeypatch
):
    """A server rolled back to one that doesn't know these tokens says 401, and
    one that can't ask the provider says 503. Neither costs the sign-in."""
    logs = tmp_path / "logs"
    logs.mkdir()

    def start(port: int | None = None, **extra: str) -> Server:
        return _start_server(two, backing.database_url, backing.bucket, logs, extra, port)

    server = start(**TRUSTED)
    port = int(server.app_url.rsplit(":", 1)[1])
    home = tmp_path / "home"
    home.mkdir()
    cli = Cli(server=server, home=home)
    try:
        email = unique_email("Rob Rollback")
        ok(cli.login(email, "--provider", "one"))
        _stop(server)
        off = {f"AUTH_{p}_CLI_{v}": "" for p in ("ONE", "ALL") for v in ("CLIENT_ID", "AUDIENCE")}
        server = start(port, **TRUSTED, **off)
        rolled_back = cli.run("whoami", check=False)
        assert rolled_back.returncode == 3
        assert f"{server.app_url} refused this sign-in" in rolled_back.stderr
        assert len(cli.credentials()) == 1
        _stop(server)

        # Forward again, but the server hasn't got the provider's keys yet.
        server = start(port, **TRUSTED)
        monkeypatch.setattr(two.tenants["one"], "down", True)
        away = cli.run("whoami", check=False)
        assert away.returncode == 1, away.stderr
        assert len(cli.credentials()) == 1
        # And neither can the command line ask it.
        age(cli)
        away = cli.run("whoami", check=False)
        assert away.returncode == 1
        assert two.tenants["one"].issuer in away.stderr and "you stay logged in" in away.stderr
        monkeypatch.setattr(two.tenants["one"], "down", False)
        deadline = time.time() + 30
        while cli.run("whoami", check=False).returncode != 0:
            assert time.time() < deadline, "the server never asked the provider again"
            time.sleep(1)
        assert_still_renews(cli, email)
    finally:
        _stop(server)


# ---------------------------------------------------------------- leaving


@pytest.mark.parametrize("reachable", [True, False], ids=["reachable", "unreachable"])
def test_logout(cli: Cli, two: MockIdp, monkeypatch, reachable: bool):
    email = unique_email("Lou Logout")
    ok(cli.login(email, "--provider", "one"))
    kept_aside = stored(cli)["refresh_token"]
    config = save_old_token(cli)
    monkeypatch.setattr(two.tenants["one"], "down", not reachable)
    out = ok(cli.run("logout"))
    monkeypatch.setattr(two.tenants["one"], "down", False)

    assert cli.credentials() == [], "the file is gone"
    assert "pcl_old" not in config.read_text(), "the old token is gone"
    assert "It was not revoked: if " in out.stderr
    says_so = f"could not be ended at {two.tenants['one'].issuer}"
    assert (says_so in out.stderr) == (not reachable), out.stderr
    [sign_in] = sign_ins(two, email)
    assert sign_in.current == kept_aside
    renewed = renew(two.tenants["one"], kept_aside)
    assert renewed == (400 if reachable else 200), "ended at the provider"
    assert cli.run("whoami", check=False).returncode == 3


# ---------------------------------------------------------------- whose it is


def test_a_login_is_for_one_profile_and_one_server(cli: Cli, server: Server, two: MockIdp):
    email, other = unique_email("Ann Default"), unique_email("Bob Other")
    ok(cli.login(email, "--provider", "one"))
    assert cli.run("whoami", "--profile", "other", check=False).returncode == 3
    ok(cli.login(other, "--provider", "one", "--profile", "other"))
    assert cli.json("whoami")["email"] == email
    assert cli.json("whoami", "--profile", "other")["email"] == other

    # The same profile at another server, which has a provider of its own.
    elsewhere = Cli(server=server, home=cli.home)
    refused = elsewhere.run("whoami", check=False)
    assert refused.returncode == 3
    assert f"run `parcel login --server {server.app_url}`" in refused.stderr
    third = unique_email("Cyd Elsewhere")
    # This one doesn't take its provider's word for an address, so a person
    # comes by the web first.
    refused = elsewhere.login(third)
    assert refused.returncode == 3 and "once before using the command line" in refused.stderr
    server.sign_in(third).close()
    ok(elsewhere.login(third))
    assert elsewhere.json("whoami")["email"] == third
    assert cli.json("whoami")["email"] == email
    assert len(cli.credentials()) == 3


def test_no_code_or_token_is_ever_shown(cli: Cli, at_two: Server, two: MockIdp, tmp_path: Path):
    email = unique_email("Sia Silent")
    said: list[str] = []

    def run(*args: str, code: int = 0) -> None:
        result = cli.run(*args, check=False)
        assert result.returncode == code, (args, result.stderr)
        said.append(result.stdout + result.stderr)

    def login(*args: str, **kw) -> None:
        result = cli.login(email, "--provider", "one", *args, **kw)
        said.append(result.stdout + result.stderr)

    page = tmp_path / "page.html"
    page.write_text("<title>Quiet</title>")
    login(answer=lambda address: address.replace("state=", "state=x") + "\n" + address)
    login()  # in the place of the first
    login(answer=lambda address: address.replace("code=", "code=x"))  # refused at the exchange
    for args in (("whoami",), ("whoami", "--json"), ("list", "--json"), ("publish", str(page))):
        run(*args)
    run("config", "show")
    run("info", "abcdefghijkm", code=4)
    age(cli)
    run("whoami", "--json")
    two.tenants["one"].down = True
    age(cli)
    run("whoami", code=1)
    two.tenants["one"].down = False
    sign_ins(two, email)[-1].over = True
    run("whoami", code=3)
    login()
    run("logout")

    secrets = set(two.cli_secrets)
    assert len(secrets) > 12
    said.append(at_two.log_path.read_text())
    for secret in secrets:
        for text in said:
            assert secret not in text


# ---------------------------------------------------------------- the stand-in


def test_the_mock_provider_is_strict_with_a_command_line(two: MockIdp, at_two: Server):
    """The provider behind these tests refuses what slauth refuses, so a command
    line that did it wrong would fail here first. Each is wrong in one thing."""
    tenant = two.tenants["one"]
    verifier = "v" * 43
    digest = hashlib.sha256(verifier.encode()).digest()
    base = {
        "response_type": "code",
        "client_id": "parcel-cli",
        "redirect_uri": "http://127.0.0.1:50123/callback",
        "scope": "openid offline_access parcel:read",
        "resource": f"{at_two.app_url}/api",
        "state": "s" * 32,
        "nonce": "n" * 32,
        "code_challenge": _b64url(digest),
        "code_challenge_method": "S256",
        "login_hint": unique_email("Strict"),
    }

    def authorize(**change: str) -> httpx.Response:
        return httpx.get(f"{tenant.issuer}/authorize", params={**base, **change})

    for redirect_uri in (
        "http://127.0.0.1:50123/callback/",
        "http://localhost:50123/callback",
        "http://127.0.0.1/callback",
        "https://127.0.0.1:50123/callback",
    ):
        answer = authorize(redirect_uri=redirect_uri)
        assert (answer.status_code, answer.text) == (400, "not this client's redirect_uri")
    assert authorize(resource="https://parcel.example/api").json()["error"] == "invalid_target"
    assert "error=invalid_request" in authorize(scope="openid admin").headers["location"]

    def exchange(code: str, **change: str) -> str:
        form = {
            "grant_type": "authorization_code",
            "client_id": "parcel-cli",
            "code": code,
            "redirect_uri": base["redirect_uri"],
            "code_verifier": verifier,
            **change,
        }
        answer = httpx.post(f"{tenant.issuer}/token", data=form)
        return "" if answer.status_code == 200 else answer.json()["error_description"]

    def code() -> str:
        return query_of(authorize().headers["location"])["code"]

    good = code()
    assert exchange(good) == ""
    assert exchange(good) == "unknown or reused code"
    assert exchange(code(), code_verifier="w" * 43) == "PKCE verifier does not match the challenge"
    moved = exchange(code(), redirect_uri="http://127.0.0.1:50124/callback")
    assert moved == "redirect_uri differs from /authorize"


@pytest.mark.parametrize("when", ["waiting", "answer lost", "asked"])
def test_ctrl_c_leaves_no_sign_in(cli: Cli, two: MockIdp, monkeypatch, when: str):
    monkeypatch.setattr(two.tenants["one"], "device", "on")
    before = len(two.cli_sign_ins)
    terminal = cli.at_a_terminal("login", "--device", "--provider", "one")
    code = terminal.wait_for(r"\b[A-Z]{4}-[A-Z]{4}\b")[0]
    if when == "answer lost":
        two.lose_the_answer = True
    if when != "waiting":
        two.approve_code(code, unique_email("Cee"))
    if when == "asked":
        terminal.wait_for(QUESTION)
    if when == "answer lost":
        deadline = time.time() + 20
        while two.lose_the_answer:
            assert time.time() < deadline, terminal.screen
            time.sleep(0.02)
    terminal.process.send_signal(2)
    assert terminal.finish() == 3, terminal.screen
    # And by that, not by what the wait would have come to.
    ended_by = "the login was cancelled" if when == "asked" else "the sign-in was stopped"
    assert ended_by in terminal.screen
    begun = two.cli_sign_ins[before:]
    assert len(begun) == (when != "waiting")
    assert all(sign_in.over for sign_in in begun)
    assert "live on" not in terminal.screen and "could not be ended" not in terminal.screen
    assert cli.credentials() == []


def test_ctrl_c_after_a_lost_answer_tells_what_may_be_left(cli: Cli, two: MockIdp, monkeypatch):
    """Where to end one sign-in would end others, nothing is asked any more."""
    monkeypatch.setattr(two.tenants["all"], "device", "on")
    email = unique_email("May Bee")
    terminal = cli.at_a_terminal("login", "--device", "--provider", "all")
    code = terminal.wait_for(r"\b[A-Z]{4}-[A-Z]{4}\b")[0]
    two.lose_the_answer = True
    two.approve_code(code, email)
    deadline = time.time() + 20
    while two.lose_the_answer:
        assert time.time() < deadline, terminal.screen
        time.sleep(0.02)
    terminal.process.send_signal(2)
    assert terminal.finish() == 3, terminal.screen
    assert "the sign-in was stopped" in terminal.screen
    assert "note: a sign-in may live on at" in terminal.screen
    [sign_in] = sign_ins(two, email)
    assert not sign_in.over


def test_ctrl_c_is_heard_at_a_terminal_that_has_stalled(cli: Cli, two: MockIdp, monkeypatch):
    """Nothing the command writes arrives, its last words included."""
    monkeypatch.setattr(two.tenants["one"], "device", "on")
    terminal = cli.at_a_terminal("login", "--device", "--provider", "one")
    try:
        terminal.wait_for(r"Waiting for you to approve it \(Ctrl-C to cancel\)")
        terminal.stall()
        presses = 0
        while terminal.process.poll() is None and presses < 20:
            terminal.process.send_signal(2)
            presses += 1
            time.sleep(0.5)
        assert terminal.process.poll() == 130, f"after {presses} presses"
    finally:
        terminal.close()


def test_a_lost_answer_is_told(cli: Cli, two: MockIdp, monkeypatch):
    """The code was good only once: signing in again is all that helps."""
    monkeypatch.setattr(two.tenants["one"], "device", "on")
    email = unique_email("Lost Lea")
    terminal = cli.at_a_terminal("login", "--device", "--provider", "one")
    code = terminal.wait_for(r"\b[A-Z]{4}-[A-Z]{4}\b")[0]
    two.lose_the_answer = True
    two.approve_code(code, email)
    assert terminal.finish() == 3, terminal.screen
    assert "an answer of the provider's was lost" in terminal.screen
    assert re.search(r"run `parcel login.*` again", terminal.screen), terminal.screen
    [sign_in] = sign_ins(two, email)
    assert sign_in.over
    assert cli.credentials() == []


@pytest.mark.parametrize("provider", ["one", "all"])
@pytest.mark.parametrize("way", ["browser", "paste"])
def test_a_lost_answer_to_the_browsers_code_is_told(
    cli: Cli, two: MockIdp, tmp_path: Path, way: str, provider: str
):
    email = unique_email("Lost Lou")
    if way == "browser":
        cli.bin_dir = tmp_path / "bin"
        stand_in_openers(cli.bin_dir)
        terminal = cli.at_a_terminal("login", "--provider", provider, DISPLAY=":0")
    else:
        terminal = cli.at_a_terminal("login", "--no-browser", "--provider", provider)
    authorize = terminal.wait_for(r"http\S+/authorize\?\S+")[0]
    two.lose_the_answer = True
    back = two.browse(authorize, email)
    if way == "browser":
        httpx.get(back)
    else:
        terminal.type(back)
    assert terminal.finish() == 3, terminal.screen
    assert not two.lose_the_answer
    assert "an answer of the provider's was lost" in terminal.screen
    assert re.search(r"run `parcel login.*` again", terminal.screen), terminal.screen
    [sign_in] = sign_ins(two, email)
    # Ended where that ends nothing else, and told of where it isn't.
    assert sign_in.over == (provider == "one")
    told = "note: a sign-in may live on at" in terminal.screen
    assert told == (provider == "all"), terminal.screen
    assert cli.credentials() == []


def test_ctrl_c_while_the_browser_is_waited_for(cli: Cli, two: MockIdp, tmp_path: Path):
    cli.bin_dir = tmp_path / "bin"
    stand_in_openers(cli.bin_dir)
    before = len(two.cli_sign_ins)
    terminal = cli.at_a_terminal("login", "--provider", "one", DISPLAY=":0")
    terminal.wait_for("Waiting for you to sign in")
    terminal.process.send_signal(2)
    assert terminal.finish() == 3, terminal.screen
    assert "the sign-in was stopped" in terminal.screen
    assert len(two.cli_sign_ins) == before
