#!/usr/bin/env python3
"""slsmoke: the post-deploy smoke kit (stridelabs-ai/slauth, docs/smoke-convention.md).

Two stdlib-only files, owned and tested in slauth and vendored byte-identical by every
app at the same paths: this one (the client and the runner) and `slsmoke_fakes.py` (the
test doubles an app's own smoke tests use). `scripts/slsmoke.pin` holds the kit version,
the slauth commit they were copied from and each file's sha256; `python3
scripts/slsmoke.py pin-check` is the lint step that checks it (`pin-update` rewrites the
hashes, for slauth's own maintenance). Python 3.11 or later (tomllib).

An app's `scripts/smoke.py` declares itself and hands over to the kit:

    import slsmoke

    APP = slsmoke.App(
        "parcel",
        envs={"production": slsmoke.Env(url=..., issuer=..., serving=slsmoke.CloudRun(...))},
        fields={"pat": ["pat"]},
        rollback=slsmoke.Rollback(command="...", migrations=["crates/x/migrations"]),
    )

    @APP.check("signin.read", tier="signin", since="v2026.12.21")
    def signin_read(run):
        answer = run.call("GET", "/api/v1/items", bearer=run.get("token").access)
        run.expect(answer, 200, what="GET /api/v1/items")
        run.pass_("GET /api/v1/items 200")

    if __name__ == "__main__":
        APP.main()

THE COMMAND (one shape in every app, 3.5; `scripts/smoke.py --help` describes each flag):

  scripts/smoke.py <local|staging|production> [--tag <release tag>]
      [--no-feature | --feature] [--only <tier or id,...>] [--skip <tier or id,...>]
      [--url <origin>] [--json <file>] [--credential-stdin] [--setup]
      [--record [--report-only]] [--deployed] [--drill-fail <check id>]

  Beyond 3.5, for the failure procedure (3.8) and its bookkeeping: [--confirm <run id>]
  [--session <token>] [--incident <id> show|discussing|wake|rolling-back|rolled-back|stopped]
  [--workflow-run <id>] [--attempt <n>] (with --deployed) [--feature-reconciled --scenario <name>]
  [--abandon] [--superseded]. `--record-id <id>` binds --deployed, --abandon, --superseded or
  a smoke to the one record --record printed: a late command never touches a later deploy's.
  `--expect-revision <name>` (staging and production) names the revision this deploy made,
  for --deployed, --superseded and the smoke: nothing is credited to a deploy that another
  one replaced, nor when the service changed during the run. `--tag` is required for staging and
  production, except with --setup, --incident and --abandon. --only or --skip is a partial
  run, never a pass.

EXIT CODES: 0 PASS; 1 FAIL (a required check failed); 2 nothing is a verdict: it couldn't
start (usage, a refused host, no credential or a missing field, a file others can read, the
lock held, slauth's discovery unreachable), or it stopped on an uncaught error in the kit or
the app's smoke, or on Ctrl-C (it still cleans up; a second Ctrl-C stops at once);
3 NOT A PASS (nothing failed, but a required check didn't run; or, with --expect-revision,
another deploy took over during the run, whatever the checks said).

OUTPUT: one line per check, `<STATUS> <tier>.<name>: <detail>` with STATUS PASS, FAIL,
WARN (a report-only check failed), NOTRUN or SKIP; `IMPACT` after a FAIL; `INFO` while a
feature runs; `RESULT fast ...`, `RESULT feature ...`, `RESULT <verdict>`; then `NEXT`
lines saying what the deployer does. Only allowlisted diagnostics are printed: statuses,
check ids, claim names, counts, host names, route templates. Never a password, token,
cookie, TOTP secret, database URL, a URL's path or query, a response body or an
exception's text: an uncaught error prints its type and line only.

RUN ORDER (3.2): build, health, anon; one password sign-in at slauth (`signin.slauth`,
then `signin.not-admin`), kept when --tag is too old for every check that needs it; the signin, mcp, pat, write and ui checks on that session; logs;
`RESULT fast` (flushed); the feature, only if every fast check passed; cleanup while signed
in (the app's own cleanups; a second user's client's `cleanup.revoke.<table>`,
`.disconnect.<table>`, `.signout.<table>`; `cleanup.revoke`, `cleanup.disconnect`);
`cleanup.signout` last; the overall `RESULT`.

FILES in `~/.local/state/slsmoke/<app>/`, outside every checkout, so that a session confined
to a worktree can write them (none holds a secret): the run lock
`run-<app>-<env>.lock` (one smoke per app and environment; a second run exits 2); the
deploy lock `deploy-<env>.lock` (from --record until the smoke's verdict); the deployment
records `deploy-<env>-<tag>-<UTC time>.json` (never overwritten: each --record is a new
file; the feature's state `reserved` -> `submitting` (written just before the billable
call) -> `submitted` -> `done`, its journal of ids, the smoke user it ran as and a cleanup
still due live in it; every value written there goes through the redactor); a fast failure's `failure-<run id>.json` (what --confirm compares); the incidents
`incident-<id>.json`; the TOTP state `totp-<env>-<hash>`; the JSON summaries. Kits 1 to 5
kept them in `.smoke/` of the main checkout: what is there is still read, and a deploy or an
incident recorded there is finished there, but no new file is made in it. With `root=` (a
test), `.smoke/` of that checkout holds everything.

CREDENTIALS come through one interface, `CredentialSource` (`load(env) -> dict`,
`update(env, fields)`; a source that overrides `update` can write, unless it sets
`writable = False`). `SmokeUsersFile` reads `smoke-users.toml` at the main checkout's root
(`SMOKE_USERS_FILE` may name another `smoke-users.toml` under the main checkout); before every read and
write the opened file must be a regular file owned by this user with mode 0600, else exit
2 with the fix. Its grammar is restricted so the kit can edit it safely: comments, `[env]`
and `[env.mfa]` headers, bare keys with a one-line basic or literal string or a date.
`StdinCredential` is read-only. For `local` only, SMOKE_EMAIL and SMOKE_PASSWORD may stand
in. `--setup` never writes `password`; a token it mints and can't write is revoked.

THE FAILURE PROCEDURE (3.8) is printed by the kit as NEXT lines with the incident's values;
that printed text is the normative copy. A fast FAIL in production arms nothing until a
confirmation re-run (`--no-feature --only <failed tiers> --confirm <run id>`) reproduces it;
a feature FAIL is its own confirmation. The incident file records the session token that
opened it; `--incident <id> wake --session <token>` acts only for that token, while the
incident is `armed`, within 5 minutes after its deadline, and only after re-checking what
serves (revision and digest), that no deploy run is queued or in progress, and the app's
own conditions. A late wake, another session, a changed revision or a missing digest sets
`stopped`, and no deployment record is ever rolled back twice. The incident is read and
changed only under the run lock. A session that was resumed, restarted or compacted since
its report never wakes: the kit can't tell, so the printed procedure says so (a residual).

Every external command (git, gcloud, gh) goes through one runner, `run_command`, which an
App's `run_cli(..., runner=...)` replaces in tests; the clock and sleep are injectable the
same way (`Clock`). A process that imported `slsmoke_fakes` must pass `root` and `runner`.
"""

from __future__ import annotations

import argparse
import base64
import contextlib
import dataclasses
import datetime
import fcntl
import functools
import hashlib
import hmac
import http.client
import http.cookiejar
import ipaddress
import json
import os
import pwd
import re
import secrets
import socket
import ssl
import stat
import struct
import subprocess
import sys
import threading
import time
import tomllib
import traceback
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

KIT_VERSION = "6"

PASS, FAIL, WARN, NOTRUN, SKIP = "PASS", "FAIL", "WARN", "NOTRUN", "SKIP"
ABSENT = "ABSENT"  # a reconcile hook's word: no job exists under the scenario's name
V_PASS, V_FAIL, V_NOT_A_PASS = "PASS", "FAIL", "NOT A PASS"
EXIT_CODES = {V_PASS: 0, V_FAIL: 1, V_NOT_A_PASS: 3}
EXIT_CANT_START = 2

TIERS = (
    "build",
    "health",
    "anon",
    "signin",
    "mcp",
    "pat",
    "write",
    "ui",
    "logs",
    "feature",
)
NO_CREDENTIAL_TIERS = ("build", "health", "anon")
SIGNED_IN_TIERS = ("signin", "mcp", "pat", "write", "ui")
MINIMUM_TIERS = ("health", "anon", "signin")
KIT_CHECKS = ("signin.slauth", "signin.not-admin")  # the sign-in every run makes
REVISION_CHECK = "build.revision"  # --expect-revision's; never selected
REPORT_ONLY_TIERS = ("logs", "ui")
SECRET_FIELDS = ("password", "totp_secret", "pat", "email", "token")  # of a credential
ENVIRONMENTS = ("local", "staging", "production")

DEFAULT_IMPACT = {
    "build": "the deployed build may not be the release intended",
    "health": "{app} or a dependency it reports is down or degraded",
    "anon": "a protected route answers without a credential",
    "signin": "users can't sign in to {app}",
    "mcp": "MCP clients can't use {app}'s tools",
    "pat": "stored tokens for {app} stop working",
    "write": "users can't save changes in {app}",
    "ui": "a page of {app} doesn't render",
    "logs": "{app} is logging errors",
    "feature": "{app}'s core job fails for users",
    "cleanup": "smoke sessions, tokens or objects may be left behind",
}

REQUEST_TIMEOUT = 30.0
REQUEST_LIMIT = 300  # one run's runaway guard (3.4)
FEATURE_REQUESTS = 40  # the feature's, beyond its declared polls: create, checks
CLEANUP_REQUESTS = 40  # each cleanup's: the feature's, then the final one's reserve
MAX_BODY = 8 * 1024 * 1024
BODY_CHUNK = 64 * 1024  # a body is read in chunks, each inside the budget
FAST_BUDGET = 120.0
SLAUTH_FAST_BUDGET = 300.0
CLEANUP_BUDGET = 30.0
SETUP_BUDGET = 300.0  # --setup's steps; its cleanup has its own, as a run's does
READ_BUDGET = 30.0  # one read outside a run's parts: the preflight, a /version
FEATURE_MAX_BUDGET = 1800.0
FEATURE_CLEANUP_RESERVE = 120.0
TOKEN_REFRESH_MARGIN = 120.0
BUSY_TRIES = 3
BUSY_DELAY = 5.0
DISCUSSION_WINDOW = 900
WAKE_WINDOW = 300
ALERT_EVERY = 3600
TOTP_STEP_SECONDS = 30
REDIRECT_HOPS = 12
STATE_HOME = ".local/state/slsmoke"  # under the user's home
# Every state file is synced to disk. `slsmoke_fakes` turns it off for the test process that
# imports it (a smoke never does): a suite writes thousands of throwaway files.
SYNC = True
# `slsmoke_fakes` sets it: `run_cli` then wants a root and a runner, or a test that forgot one
# would work on the real checkout, its credentials and the machine's own gcloud.
TESTING = False


# --- errors ---------------------------------------------------------------------------


class KitError(Exception):
    """The run can't start or go on: exit 2, nothing tested. Its text is the kit's own
    wording, never a value read from a file or a response."""


class Outcome(Exception):
    """Ends a check with a status. `code` classifies a NOTRUN (feature.upstream,
    feature.unclassified, cleanup.incomplete, budget, guard, storage, user)."""

    status = FAIL

    def __init__(self, detail: str = "", code: str | None = None):
        super().__init__(detail)
        self.detail = detail
        self.code = code


class Failed(Outcome):
    status = FAIL


class NotRun(Outcome):
    status = NOTRUN


class OverBudget(NotRun):
    def __init__(self, detail: str = "the time budget ran out"):
        super().__init__(detail, code="budget")


class Unreachable(Exception):
    """A request got no answer: the service is down, or the operator's network is."""

    def __init__(self, origin: str, kind: str):
        super().__init__(kind)
        self.origin = origin
        self.kind = kind


# --- small helpers ------------------------------------------------------------------------

_DEFAULT_PORTS = {"http": 80, "https": 443}


def origin_of(url: str) -> str:
    """`scheme://host[:port]`, lowercase, with the default port left out."""
    parts = urllib.parse.urlsplit(url)
    scheme = (parts.scheme or "").lower()
    host = (parts.hostname or "").lower()
    if ":" in host:
        host = f"[{host}]"
    try:
        port = parts.port
    except ValueError:
        port = None
    if port and port != _DEFAULT_PORTS.get(scheme):
        return f"{scheme}://{host}:{port}"
    return f"{scheme}://{host}"


def host_of(url: str) -> str:
    return (urllib.parse.urlsplit(url).hostname or "").lower()


def is_local_host(host: str, declared=()) -> bool:
    """A local host, whose TLS isn't verified (mkcert): a loopback address, `localhost`,
    or one of the hosts the local environment declares (`declared`). No name pattern."""
    host = (host or "").lower().strip("[]")
    if host == "localhost" or host in {d.lower() for d in declared}:
        return True
    return _is_loopback_ip(host)


def _is_loopback_ip(host: str) -> bool:
    try:
        return ipaddress.ip_address(host.strip("[]")).is_loopback
    except ValueError:
        return False


def _query(url: str) -> dict[str, list[str]]:
    """A URL's query parameters, every value of each, blank ones too."""
    return urllib.parse.parse_qs(
        urllib.parse.urlsplit(url).query, keep_blank_values=True
    )


def same_endpoint(url: str, expected: str) -> bool:
    """`url` is `expected`'s endpoint: the same scheme, host, port and path (a URL that
    only starts with it is another endpoint), carrying each of `expected`'s query
    parameters with the same values. Others (`code`, `state`, `iss`) may be added."""
    got, wanted = urllib.parse.urlsplit(url), urllib.parse.urlsplit(expected)
    if origin_of(url) != origin_of(expected) or (got.path or "/") != (
        wanted.path or "/"
    ):
        return False
    params = _query(url)
    return all(params.get(name) == values for name, values in _query(expected).items())


# slauth's routes and the templates the kit names: a server's path is printed only as
# one of these, or as one of the app's own (App.routes).
SLAUTH_ROUTES = frozenset(
    (
        "/",
        "/login",
        "/no-access",
        "/consent",
        "/logout/confirm",
        "/tokens",
        "/oauth/login",
        "/oauth/consent",
        "/oauth/logout",
        "/oauth2/auth",
        "/oauth2/token",
        "/oauth2/revoke",
        "/oauth2/sessions/logout",
        "/userinfo",
        "/.well-known/openid-configuration",
        "/.well-known/jwks.json",
        "/api/v1/session",
        "/api/v1/me",
        "/api/v1/account/login",
        "/api/v1/account/login/second-factor",
        "/api/v1/account/session",
        "/api/v1/account/logout",
        "/api/v1/admin/whoami",
        "/api/v1/oauth/consent",
        "/api/v1/oauth/consent/accept",
        "/api/v1/oauth/connected-apps",
        "/api/v1/pat",
        "/api/v1/pat/{id}",
        "/api/v1/pat/validate",
    )
)
# An app's routes the kit's own checks call by default (check_version, check_health).
KIT_APP_ROUTES = ("/version", "/health")


def route_of(url: str) -> str:
    """A URL's path when it is one of slauth's routes (`SLAUTH_ROUTES`), else `another
    page`: never a path or query a server chose."""
    path = urllib.parse.urlsplit(url).path or "/"
    return path if path in SLAUTH_ROUTES else "another page"


def b64url_json(segment: str):
    return json.loads(base64.urlsafe_b64decode(segment + "=" * (-len(segment) % 4)))


def jwt_parts(token: str) -> tuple[dict, dict]:
    """A JWT's header and claims, unverified. ValueError for anything else."""
    pieces = token.split(".") if isinstance(token, str) else []
    if len(pieces) != 3:
        raise ValueError("not a JWT")
    try:
        header, claims = b64url_json(pieces[0]), b64url_json(pieces[1])
        header.items(), claims.items()  # both must be JSON objects
    except (ValueError, TypeError, AttributeError) as error:
        raise ValueError("not a JWT") from error
    return header, claims


_TAG = re.compile(r"^v(\d{4})\.(\d{2})\.(\d{2})(?:\.(\d+))?$")


def parse_tag(tag: str | None) -> tuple | None:
    """`vYYYY.MM.DD[.N]` as a comparable tuple; None for anything else."""
    match = _TAG.match(tag) if isinstance(tag, str) else None
    if not match:
        return None
    return tuple(int(part or 0) for part in match.groups())


def is_release_tag(tag: str | None) -> bool:
    return parse_tag(tag) is not None


def safe_word(value, limit: int = 60) -> str:
    """A server's code word (`invalid_target`), or `?`: never free text."""
    text = str(value or "")
    return text if re.fullmatch(rf"[A-Za-z0-9_.:-]{{1,{limit}}}", text) else "?"


_safe_word = safe_word  # its name before kit 2, which apps call


def _iso(epoch: float) -> str:
    """UTC, to the microsecond: a record made in the same second an incident closed
    still compares as later."""
    moment = datetime.datetime.fromtimestamp(epoch, datetime.UTC)
    return moment.strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def _stamp(epoch: float) -> str:
    return time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(epoch))


def _hhmm(epoch: float) -> str:
    return time.strftime("%H:%M", time.localtime(epoch))


def _parse_time(text: str | None) -> float | None:
    if not text:
        return None
    try:
        value = datetime.datetime.fromisoformat(text)
    except (TypeError, ValueError):
        return None
    if value.tzinfo is None:
        value = value.replace(tzinfo=datetime.UTC)
    return value.timestamp()


# --- redaction --------------------------------------------------------------------------

_URL = re.compile(r"[A-Za-z][A-Za-z0-9+.-]*://[^\s'\"<>()\[\]{},]+")
_PATH = re.compile(r"(?<![\w.~%/:-])/[^\s'\"<>()\[\],;]*")
_CONTROL = re.compile(r"[\x00-\x1f\x7f]")


def _trailing(text: str) -> tuple[str, str]:
    trail = ""
    while text and text[-1] in ".;:":
        text, trail = text[:-1], text[-1] + trail
    return text, trail


class Redactor:
    """Every line the kit prints or writes passes through here. Known secret values are
    replaced; a URL keeps its origin only unless it is one the app declared public (its
    base, the issuer, a resource). A bare path is printed as the route template it
    matches (slauth's routes and the app's own, `/api/items/{id}`), its query as `?…`;
    any other path as `/…` alone (no segment of it is assumed public), unless it is under
    a public path (the main checkout)."""

    def __init__(self):
        self.values: set[str] = set()
        self.public: set[str] = set()
        self.public_paths: set[str] = set()
        self.routes: dict[str, re.Pattern] = {}
        self.declare_routes(*SLAUTH_ROUTES)

    def secret(self, value) -> None:
        if isinstance(value, str) and len(value) >= 4:
            self.values.add(value)
            self.values.add(urllib.parse.quote(value, safe=""))
            self.values.add(urllib.parse.quote_plus(value))

    def declare_public(self, *urls: str) -> None:
        self.public.update(url.rstrip("/") for url in urls if url)

    def declare_public_path(self, *paths: str) -> None:
        self.public_paths.update(str(p).rstrip("/") for p in paths if p)

    def declare_routes(self, *templates: str) -> None:
        """Route templates: `{name}` stands for one segment, printed as `{name}`."""
        for template in templates:
            pieces = re.split(r"\{\w+\}", template)
            self.routes[template] = re.compile("[^/]+".join(map(re.escape, pieces)))

    def __call__(self, text, limit: int | None = 300) -> str:
        text = str(text)
        for value in sorted(self.values, key=len, reverse=True):
            text = text.replace(value, "[redacted]")
        text = _PATH.sub(self._path, _URL.sub(self._url, text))
        text = _CONTROL.sub(" ", text)
        return (
            text if limit is None or len(text) <= limit else text[: limit - 3] + "..."
        )

    def _url(self, match: re.Match) -> str:
        url, trail = _trailing(match.group(0))
        if url.rstrip("/") in self.public:
            return url + trail
        parts = urllib.parse.urlsplit(url)
        cut = parts.path not in ("", "/") or parts.query or parts.fragment
        return origin_of(url) + ("/…" if cut else "") + trail

    def _path(self, match: re.Match) -> str:
        path, trail = _trailing(match.group(0))
        if any(path == p or path.startswith(p + "/") for p in self.public_paths):
            return path + trail
        bare, query = re.split(r"[?#]", path, maxsplit=1)[0], re.search(r"[?#]", path)
        for template, pattern in self.routes.items():
            if bare == template or pattern.fullmatch(bare):
                return template + ("?…" if query else "") + trail
        return "/…" + ("?…" if query else "") + trail


# --- the clock and the command runner -------------------------------------------------


class Clock:
    """Monotonic time for budgets, wall time for records and TOTP, and the sleep. Tests
    pass one that advances without waiting."""

    def now(self) -> float:
        return time.monotonic()

    def time(self) -> float:
        return time.time()

    def sleep(self, seconds: float) -> None:
        if seconds > 0:
            time.sleep(seconds)


@dataclasses.dataclass
class CmdResult:
    code: int
    stdout: str = ""
    stderr: str = ""


def run_command(argv, *, cwd=None, timeout: float = 120.0, stdin: str | None = None):
    """The one way the kit runs git, gcloud and gh. A missing program is exit 127, a
    timeout 124; their output is parsed, never printed. They run without CLOUDSDK_CONFIG, so
    gcloud is the machine's default configuration whatever the caller exported: a deploy
    command that reads what serves beside the smoke uses `env -u CLOUDSDK_CONFIG gcloud`."""
    env = {k: v for k, v in os.environ.items() if k != "CLOUDSDK_CONFIG"}
    try:
        done = subprocess.run(
            list(argv),
            check=False,
            cwd=cwd,
            env=env,
            input=stdin,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except FileNotFoundError:
        return CmdResult(127)
    except subprocess.TimeoutExpired:
        return CmdResult(124)
    return CmdResult(done.returncode, done.stdout, done.stderr)


# --- HTTP ---------------------------------------------------------------------------------


class Secret:
    """A credential and the origins it may be sent to. `str()` never shows it."""

    def __init__(self, value: str, origins):
        self.value = value
        self.origins = {origin_of(o) for o in origins if o}

    def __repr__(self) -> str:
        return "Secret([redacted])"

    __str__ = __repr__


class Response:
    def __init__(self, status: int, headers, body: bytes, url: str):
        self.status = status
        self.headers = headers
        self.body = body
        self.url = url

    def header(self, name: str) -> str:
        return (self.headers.get(name) if self.headers is not None else None) or ""

    @property
    def location(self) -> str:
        return urllib.parse.urljoin(self.url, self.header("Location"))

    @property
    def is_redirect(self) -> bool:
        return self.status in (301, 302, 303, 307, 308)

    @property
    def retry_after(self) -> str:
        value = self.header("Retry-After").strip()
        return value if value.isdigit() else "unknown"

    def json(self):
        try:
            return json.loads(self.body)
        except (ValueError, UnicodeDecodeError):
            return None

    def obj(self, what: str = "the answer") -> dict:
        """The body as a JSON object, or a FAIL for a malformed answer."""
        value = self.json()
        if not isinstance(value, dict):
            raise Failed(f"{what}: {self.status}, but not a JSON object")
        return value

    def problem_code(self) -> str:
        body = self.json()
        if not isinstance(body, dict):
            return "?"
        return _safe_word(body.get("code") or body.get("error") or "")


def _limited(answer: Response, what: str) -> NotRun:
    """A 429: NOTRUN with the Retry-After it gave."""
    return NotRun(f"{what}: 429, retry after {answer.retry_after}s", code="limited")


def _storage_fault(detail: str) -> NotRun:
    """A storage host's own trouble, which isn't the app's."""
    return NotRun(f"blocked by the storage host: {detail}", code="storage")


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


_UNSAFE = ("POST", "PUT", "PATCH", "DELETE")


def _seconds(value) -> float:
    """A call's own `timeout`: a positive, finite number of seconds."""
    number = isinstance(value, (int, float)) and not isinstance(value, bool)
    if not number or not 0 < value < float("inf"):  # NaN compares false
        raise KitError("a call's timeout is a positive number of seconds")
    return float(value)


class Http:
    """The kit's only HTTP client. Every request:
    - goes only to an allowlisted origin (storage hosts only credential-less);
    - ignores proxy variables (`ProxyHandler({})`) and follows no redirect by itself;
    - keeps one cookie jar per origin (scheme, host and port), so a cookie goes back only
      to the origin that set it, and registers every cookie value with the redactor;
    - sends a credential (`bearer`, or an `Authorization` or `Cookie` header, given as a
      `Secret`) only to an origin it is bound to;
    - verifies TLS, except for a local host (loopback, `localhost`, `local_hosts`);
    - carries `User-Agent: slsmoke/<kit> (<app>; <env>)`;
    - times out after 30 s without an answer or a byte of it (`timeout`, or a request's
      own), or at the current budget's end (then it is the budget's NOTRUN);
    - counts each request it sends toward the run's runaway guard (`limit`, 300) and the
      current part's cap inside it (`start_phase`); one the guard refuses isn't sent and
      counts toward nothing. Nothing resets the run's count, and only the kit's own few
      reads of what serves are outside both limits (`aside`)."""

    def __init__(
        self,
        *,
        allow,
        storage=(),
        user_agent: str,
        clock: Clock | None = None,
        timeout: float = REQUEST_TIMEOUT,
        limit: int | None = REQUEST_LIMIT,
        redactor: Redactor | None = None,
        local_hosts=(),
    ):
        self.allow = {origin_of(o) for o in allow if o}
        self.storage = {origin_of(o) for o in storage if o}
        self.user_agent = user_agent
        self.clock = clock or Clock()
        self.timeout = timeout
        self.redactor = redactor or Redactor()
        self.local_hosts = tuple(h.lower() for h in local_hosts if h)
        self._guard = {
            "total": 0,
            "cap": limit,
            "phase": 0,
            "limit": limit,
            "lost": 0,
            "deadline": None,
        }
        self.jars: dict[str, http.cookiejar.CookieJar] = {}
        self._openers = {}

    @property
    def count(self) -> int:
        """Requests in the whole run."""
        return self._guard["total"]

    @property
    def lost(self) -> int:
        """Requests sent whose answer never came (no answer, or a time-out)."""
        return self._guard["lost"]

    @property
    def limit(self) -> int | None:
        return self._guard["limit"]

    @property
    def deadline(self) -> float | None:
        """The current budget's end (the clock's `now`), or None. Kept with the counters,
        so a sibling client (a second user's) always has the run's current one."""
        return self._guard["deadline"]

    @deadline.setter
    def deadline(self, value: float | None) -> None:
        self._guard["deadline"] = value

    @contextlib.contextmanager
    def within(self, seconds: float, *, extend: bool = False):
        """A part with a budget of its own: `seconds` from now, never past the current
        deadline (`extend`: at least `seconds`, even past it). The deadline set before
        comes back after it."""
        before = self.deadline
        end = self.clock.now() + seconds
        if before is not None:
            end = max(before, end) if extend else min(before, end)
        self.deadline = end
        try:
            yield
        finally:
            self.deadline = before

    def start_phase(self, limit: int | None, *, reserve: int = 0) -> None:
        """A part of the run with its own cap, counted from zero: at most `limit`
        requests, and never more than the run has left less `reserve` (kept for what
        follows: cleanup)."""
        cap = self._guard["cap"]
        if cap is not None:
            left = max(0, cap - self._guard["total"] - reserve)
            limit = left if limit is None else min(limit, left)
        self._guard.update(phase=0, limit=limit)

    @contextlib.contextmanager
    def aside(self, limit: int):
        """At most `limit` requests of the kit's own bookkeeping, outside the current part:
        they are counted, but take nothing from its cap or from what later parts have."""
        guard = self._guard
        phase, part_limit, total = guard["phase"], guard["limit"], guard["total"]
        guard.update(phase=0, limit=limit)
        try:
            yield
        finally:
            guard.update(phase=phase, limit=part_limit)
            if guard["cap"] is not None:
                guard["cap"] += guard["total"] - total

    def time_left(self, wanted: float) -> float:
        """`wanted` seconds, or what is left of the current budget if less; NOTRUN
        (budget) when nothing is left."""
        if self.deadline is None:
            return wanted
        left = self.deadline - self.clock.now()
        if left <= 0:
            raise OverBudget()
        return min(wanted, left)

    def sibling(self) -> Http:
        """Another client for a second user: the same allowlist, redactor, guard and
        deadline (shared, not copied), its own cookie jars."""
        other = Http(
            allow=self.allow,
            storage=self.storage,
            user_agent=self.user_agent,
            clock=self.clock,
            timeout=self.timeout,
            redactor=self.redactor,
            local_hosts=self.local_hosts,
        )
        other._guard = self._guard
        return other

    def cookie(self, name: str, origin: str) -> str | None:
        """A cookie's value as `origin`'s jar holds it, or None."""
        for cookie in self.jars.get(origin_of(origin)) or ():
            if cookie.name == name:
                return cookie.value
        return None

    def request(
        self,
        method: str,
        url: str,
        *,
        headers=None,
        body: bytes | None = None,
        json_body=None,
        form=None,
        bearer: Secret | None = None,
        storage: bool = False,
        timeout: float | None = None,
    ) -> Response:
        """One request. `timeout` is the seconds to wait for this answer, in place of the
        client's 30: like them, for each wait (to connect, for the head, for more of the
        body), and never past the current budget."""
        timeout = self.timeout if timeout is None else _seconds(timeout)
        target = origin_of(url)
        headers = dict(headers or {})
        sensitive = [n for n in headers if n.lower() in ("authorization", "cookie")]
        if storage:
            if target not in self.storage:
                raise Failed(f"refused: {host_of(url)} isn't a declared storage host")
            if bearer is not None or sensitive:
                raise KitError("a storage fetch never carries a credential")
        elif target not in self.allow:
            raise Failed(
                f"refused: {host_of(url)} isn't on this environment's allowlist"
            )
        for name in sensitive:
            value = headers[name]
            if not isinstance(value, Secret) or target not in value.origins:
                raise KitError(
                    f"a {name} header goes only as a Secret bound to {host_of(url)}"
                )
            self.redactor.secret(value.value)
            headers[name] = value.value
        if bearer is not None and target not in bearer.origins:
            raise KitError(
                f"a credential was about to go to {host_of(url)}, an origin it isn't bound to"
            )
        if self.limit is not None and self._guard["phase"] >= self.limit:
            # Refused, never sent: it counts toward nothing.
            raise NotRun(
                f"runaway guard: more than {self.limit} requests", code="guard"
            )
        wait = self.time_left(timeout)
        capped = wait < timeout
        if json_body is not None:
            body = json.dumps(json_body).encode()
            headers.setdefault("Content-Type", "application/json")
        elif form is not None:
            body = urllib.parse.urlencode(form).encode()
            headers.setdefault("Content-Type", "application/x-www-form-urlencoded")
        headers["User-Agent"] = self.user_agent
        if bearer is not None:
            headers["Authorization"] = f"Bearer {bearer.value}"
        request = urllib.request.Request(url, data=body, method=method, headers=headers)
        request.watch = watch = _Watch(self.deadline, self.clock)
        opener = self._opener(target, cookies=not storage)
        self._guard["total"] += 1
        self._guard["phase"] += 1
        try:
            response = self._open(opener, request, wait, capped, url, timeout)
        except Unreachable:
            late = self.deadline is not None and self.clock.now() >= self.deadline
            if not (watch.fired or late):
                raise
            raise OverBudget() from None  # past the budget's end: counted as lost
        finally:
            watch.cancel()
        if watch.fired:  # an answer cut short at the budget's end
            self._guard["lost"] += 1
            raise OverBudget()
        return response

    def _open(
        self, opener, request, wait: float, capped: bool, url: str, timeout: float
    ):
        target = origin_of(url)
        try:
            with opener.open(request, timeout=wait) as answer:
                self._cookies(answer.headers)
                data = self._body(answer, timeout)
                _finish_watch(request)
                return Response(answer.status, answer.headers, data, url)
        except urllib.error.HTTPError as error:
            self._cookies(error.headers)
            try:
                data = self._body(error, timeout)
            except (OSError, http.client.HTTPException):
                data = b""
            _finish_watch(request)
            return Response(error.code, error.headers, data, url)
        except TimeoutError as error:
            raise self._timed_out(target, capped, timeout) from error
        except urllib.error.URLError as error:
            if isinstance(error.reason, TimeoutError):
                raise self._timed_out(target, capped, timeout) from error
            kind = (
                type(error.reason).__name__
                if not isinstance(error.reason, str)
                else "URLError"
            )
            self._guard["lost"] += 1
            raise Unreachable(target, f"no answer ({kind})") from error
        except (OSError, http.client.HTTPException) as error:
            self._guard["lost"] += 1
            raise Unreachable(target, f"no answer ({type(error).__name__})") from error

    def _body(self, answer, timeout: float) -> bytes:
        """The answer's body, at most MAX_BODY bytes, read in chunks. Before each, the
        socket waits at most what is left of the budget (or the per-request time-out),
        so a body sent slowly can't outlast the deadline: past it, the read stops as the
        budget's NOTRUN (the answer counts as lost), never as the service's failure."""
        sock = _socket_of(answer)
        read = getattr(answer, "read1", None) or answer.read
        data = bytearray()
        while len(data) < MAX_BODY:
            try:
                wait = self.time_left(timeout)
            except OverBudget:
                self._guard["lost"] += 1
                raise
            if sock is not None:
                with contextlib.suppress(OSError):
                    sock.settimeout(wait)
            try:
                chunk = read(min(BODY_CHUNK, MAX_BODY - len(data)))
            except TimeoutError:
                if wait < timeout:  # the budget's end, not the service's silence
                    self._guard["lost"] += 1
                    raise OverBudget() from None
                raise
            if not chunk:
                break
            data += chunk
        return bytes(data)

    def _timed_out(self, target: str, capped: bool, timeout: float):
        self._guard["lost"] += 1
        if capped:
            return OverBudget()
        return Unreachable(target, f"timed out after {timeout:g}s")

    def _cookies(self, headers) -> None:
        """Every cookie value the answer sets is a secret from now on."""
        for line in headers.get_all("Set-Cookie") or () if headers is not None else ():
            self.redactor.secret(line.partition("=")[2].split(";", 1)[0].strip('" '))

    def _opener(self, origin: str, *, cookies: bool):
        """No proxy, no redirect followed, `origin`'s own cookie jar; TLS verified except
        for a local host."""
        local = is_local_host(host_of(origin), self.local_hosts)
        key = (origin if cookies else None, local)
        if key not in self._openers:
            handlers = [
                urllib.request.ProxyHandler({}),
                _HTTPHandler(),
                _HTTPSHandler(context=_tls(local)),
                _NoRedirect(),
            ]
            if cookies:
                jar = self.jars.setdefault(origin, http.cookiejar.CookieJar())
                handlers.append(urllib.request.HTTPCookieProcessor(jar))
            self._openers[key] = urllib.request.build_opener(*handlers)
        return self._openers[key]


class _Watch:
    """One request's absolute deadline. The socket's time-out bounds each wait, not
    their sum, so a server sending its headers a byte at a time could hold the run past
    its budget: a timer shuts the socket down at the budget's end (the clock's deadline,
    as real seconds from now), and the request is the budget's NOTRUN. It is armed once
    the connection is up, so connecting has no overall bound: name resolution waits on
    the system resolver, and the TCP and TLS set-up on the socket's per-wait time-out (at
    most what is left, or 30 s) for each address tried."""

    def __init__(self, deadline: float | None, clock: Clock):
        left = None if deadline is None else max(0.0, deadline - clock.now())
        self.until = None if left is None else time.monotonic() + left
        self.fired, self.done, self.timer = False, False, None
        self.lock = threading.Lock()

    def arm(self, sock) -> None:
        if self.until is None or sock is None or self.timer is not None:
            return

        def fire():
            with self.lock:
                if self.done:  # the answer was read in time: nothing to cut short
                    return
                self.fired = True
                with contextlib.suppress(OSError):
                    sock.shutdown(socket.SHUT_RDWR)

        self.timer = threading.Timer(max(0.0, self.until - time.monotonic()), fire)
        self.timer.daemon = True
        self.timer.start()

    def finish(self) -> None:
        """The answer is read: from here the timer can't fire (`fired` stays as it was)."""
        with self.lock:
            self.done = True

    def cancel(self) -> None:
        self.finish()
        if self.timer is not None:
            self.timer.cancel()


def _finish_watch(request) -> None:
    watch = getattr(request, "watch", None)
    if watch is not None:
        watch.finish()


class _Watching:
    """Through `do_open`: each connection hands its socket, once connected, to the
    request's `_Watch`."""

    def do_open(self, http_class, req, **kwargs):
        watch = getattr(req, "watch", None)

        def connection(host, **options):
            conn = http_class(host, **options)
            connect = conn.connect

            def watched():
                connect()
                if watch is not None:
                    watch.arm(conn.sock)

            conn.connect = watched
            return conn

        return super().do_open(connection, req, **kwargs)


class _HTTPHandler(_Watching, urllib.request.HTTPHandler):
    pass


class _HTTPSHandler(_Watching, urllib.request.HTTPSHandler):
    pass


def _socket_of(answer):
    """The socket under an http.client answer (or under an HTTPError's), or None when
    http.client doesn't expose it: then each chunk's wait is the time-out set at open."""
    for stream in (answer, getattr(answer, "fp", None)):
        sock = getattr(getattr(getattr(stream, "fp", None), "raw", None), "_sock", None)
        if sock is not None and hasattr(sock, "settimeout"):
            return sock
    return None


@functools.cache
def _tls(local: bool) -> ssl.SSLContext:
    if not local:
        return ssl.create_default_context()
    relaxed = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)  # mkcert: no CA store to load
    relaxed.check_hostname = False
    relaxed.verify_mode = ssl.CERT_NONE
    return relaxed


# --- TOTP (RFC 6238) ------------------------------------------------------------------


def totp_code(secret: str, step: int) -> str:
    """The six-digit HMAC-SHA1 code for `step`, from the base32 secret."""
    clean = secret.strip().replace(" ", "").upper()
    key = base64.b32decode(clean + "=" * (-len(clean) % 8))
    digest = hmac.new(key, struct.pack(">Q", step), hashlib.sha1).digest()
    offset = digest[-1] & 0x0F
    value = int.from_bytes(digest[offset : offset + 4], "big") & 0x7FFFFFFF
    return f"{value % 1_000_000:06d}"


class Totp:
    """Codes for a step the server hasn't taken: above the last one used, by this run or
    by any run sharing the state file, and no later than the window's edge (now + 1),
    waiting for time to catch up when it must. With a state file, its exclusive lock is
    held from the password request until the code step settles (`held`), so runs for one
    user sign in one at a time and never take the same step."""

    def __init__(self, secret: str, state_path=None, clock: Clock | None = None):
        self.secret = secret
        self.state_path = state_path
        self.clock = clock or Clock()
        self.last: int | None = None
        self._held = None

    @contextlib.contextmanager
    def held(self):
        if not self.state_path:
            yield
            return
        fd = os.open(self.state_path, os.O_RDWR | os.O_CREAT, 0o600)
        with os.fdopen(fd, "r+") as state:
            fcntl.flock(state, fcntl.LOCK_EX)
            self._held = state
            try:
                yield
            finally:
                self._held = None
                fcntl.flock(state, fcntl.LOCK_UN)

    def _choose(self, last: int | None) -> int:
        def now():
            return int(self.clock.time()) // TOTP_STEP_SECONDS

        if last is None:
            return now()
        while last + 1 > now() + 1:
            self.clock.sleep(0.5)
        return max(last + 1, now())

    def next_code(self) -> str:
        if not self.state_path:
            self.last = self._choose(self.last)
            return totp_code(self.secret, self.last)
        state = self._held
        if state is None:
            raise KitError("a TOTP code was asked for outside the sign-in's lock")
        state.seek(0)
        stored = state.read().strip()
        last = int(stored) if stored.isdigit() else None
        if self.last is not None:
            last = self.last if last is None else max(last, self.last)
        step = self._choose(last)
        state.seek(0)
        state.truncate()
        state.write(str(step))
        state.flush()
        _sync(state.fileno())
        self.last = step
        return totp_code(self.secret, step)


def make_pkce(redactor: Redactor | None = None) -> tuple[str, str]:
    """(verifier, S256 challenge); the verifier is registered with `redactor` at once."""
    verifier = base64.urlsafe_b64encode(secrets.token_bytes(48)).decode().rstrip("=")
    if redactor is not None:
        redactor.secret(verifier)
    digest = hashlib.sha256(verifier.encode()).digest()
    return verifier, base64.urlsafe_b64encode(digest).decode().rstrip("=")


def is_screened(redirect: str) -> bool:
    """A redirect slauth screens every time (AD-170): a custom scheme or a loopback IP."""
    parts = urllib.parse.urlsplit(redirect)
    if parts.scheme == "http":
        return _is_loopback_ip(parts.hostname or "")
    return parts.scheme != "https"


# --- tokens --------------------------------------------------------------------------------


@dataclasses.dataclass
class TokenSet:
    """One flow's tokens. The values are `Secret`s bound to the issuer and the resource's
    origin, so they are only ever sent there; claims are read, never printed. In a local
    run with --url, a resource on the app's declared origin counts for --url's too; the
    refresh token only ever goes to the issuer."""

    client: str
    redirect: str
    resource: str | None
    access: Secret
    id_token: Secret | None
    refresh: Secret | None
    claims: dict
    header: dict
    id_claims: dict
    scope: set
    expires_at: float
    cors_origin: str | None
    revoked: bool = False
    checked: bool = False  # it passed its flow's checks (cleanup revokes it either way)

    @property
    def live(self) -> bool:
        """A refresh token, not yet revoked."""
        return self.refresh is not None and not self.revoked


# --- slauth -------------------------------------------------------------------------------


class Slauth:
    """slauth, as the SPA and a public client drive it: one cookie jar (the Http's), one
    password sign-in, the flows, then cleanup. Each refusal is classified by the decision
    table (docs/smoke-convention.md 3.5): with `under_test` false (an app's smoke) slauth's
    own trouble is NOTRUN ("blocked by slauth"); a refused smoke user is NOTRUN ("smoke user
    not usable"); slauth refusing the app's own request is FAIL. No credential request is
    ever retried."""

    def __init__(
        self,
        http: Http,
        issuer: str,
        *,
        user: dict,
        cookie: str = "__Host-slauth_session",
        under_test: bool = False,
        totp_state=None,
        clock: Clock | None = None,
        redactor: Redactor | None = None,
        note=None,
        on_refused=None,
        label: str = "smoke user",
        max_sign_ins: int | None = None,
        moved: tuple[str, str] | None = None,
    ):
        self.http = http
        self.issuer = issuer.rstrip("/")
        self.origin = origin_of(self.issuer)
        self.user = user
        self.cookie_name = cookie
        self.under_test = under_test
        self.clock = clock or http.clock
        self.redactor = redactor or http.redactor
        self.note = note or (lambda text: None)
        self.on_refused = on_refused
        self.label = label
        self.identity: str | None = None
        self.sign_ins = 0
        self.flows: list[TokenSet] = []
        self.connectors: list[tuple[str, str]] = []  # (client id, audience)
        self.signed_out = False
        self.max_sign_ins = max_sign_ins
        # (the app's declared base, --url's): a local run asks the app at another origin.
        self.moved = tuple(map(origin_of, moved)) if moved else None
        self.failed_sign_in: Outcome | None = None
        secret = (user.get("totp_secret") or "").strip()
        self.totp = Totp(secret, totp_state, self.clock) if secret else None
        for key in ("password", "totp_secret", "email"):
            self.redactor.secret(user.get(key))

    # The decision table, for an answer from slauth.

    def _fault(self, detail: str):
        """Something slauth itself got wrong."""
        if self.under_test:
            return Failed(detail)
        return NotRun(f"blocked by slauth: {detail}", code="slauth")

    def _refused(self, detail: str):
        """slauth refused the smoke user (a wrong password and a disabled user answer
        alike). FAIL only when slauth is under test and a second user was refused too."""
        if self.on_refused is not None and self.on_refused(self.label):
            return Failed(f"two smoke users refused: {detail}")
        return NotRun(f"smoke user not usable: {detail}", code="user")

    def _table(self, answer: Response, what: str) -> None:
        """A 429 (NOTRUN) or a 5xx (slauth's fault) raises; anything else returns."""
        if answer.status == 429:
            raise _limited(answer, what)
        if answer.status >= 500:
            raise self._fault(f"{what}: {answer.status}")

    def _expect(self, answer: Response, ok, what: str, *, credential=False) -> Response:
        if answer.status in (ok if isinstance(ok, tuple) else (ok,)):
            return answer
        self._table(answer, what)
        if credential and answer.status in (400, 401, 403):
            raise self._refused(f"{what} refused ({answer.problem_code()})")
        if answer.status == 401:
            raise NotRun(
                f"smoke user not usable: {what}: the session was lost", code="user"
            )
        raise Failed(f"{what}: {answer.status} {answer.problem_code()}")

    def _hop(self, url: str, what: str, refused: str) -> Response:
        """One GET of slauth's redirect chain: a redirect, or 429/5xx by the table, or
        `refused` (a FAIL)."""
        answer = self._send("GET", url, headers={"Accept": "text/html"})
        if not answer.is_redirect:
            self._table(answer, what)
            raise Failed(refused.format(status=answer.status))
        return answer

    def _landing(self, url: str) -> None:
        """slauth sent the browser to sign in again, or to its no-grant page."""
        landing = urllib.parse.urlsplit(url).path
        if landing == "/login":
            raise NotRun(
                "smoke user not usable: the session was lost (sent to /login)",
                code="user",
            )
        if landing == "/no-access":
            raise NotRun(
                "smoke user not usable: it holds no grant for this app", code="user"
            )

    def _send(self, method: str, path: str, *, route=None, **kwargs) -> Response:
        """A request to slauth: a path on the issuer, or a full URL on it. A transport
        error names the route template (`route`, or the path if it is one of slauth's)."""
        url = path if path.startswith(("http://", "https://")) else self.issuer + path
        try:
            return self.http.request(method, url, **kwargs)
        except Unreachable as error:
            where = route or route_of(url)
            raise self._fault(f"{method} {where}: {error.kind}") from None

    def _json_post(self, path: str, body) -> Response:
        return self._send(
            "POST",
            path,
            json_body=body,
            headers={"Origin": self.issuer, "Accept": "application/json"},
        )

    def session_cookie(self) -> str | None:
        return self.http.cookie(self.cookie_name, self.issuer)

    def bound(self, value: str, *origins) -> Secret:
        self.redactor.secret(value)
        return Secret(value, [self.issuer, *origins])

    # Sign-in.

    def sign_in(self) -> str:
        """The password (JSON, with the auth UI's Origin, as the SPA sends it), then the
        code step for a user with a TOTP secret. A live session is reused; a sign-in that
        failed is never retried, and `max_sign_ins` caps how many a run makes."""
        if self.identity and self.session_cookie() and not self.signed_out:
            return self.identity
        if self.failed_sign_in is not None:
            raise NotRun(
                "needs the sign-in, which didn't succeed (a credential request is never retried)"
            )
        if self.max_sign_ins is not None and self.sign_ins >= self.max_sign_ins:
            raise NotRun(
                "smoke user not usable: the session was lost mid-run (one password sign-in per run)",
                code="user",
            )
        if not self.user.get("email") or not self.user.get("password"):
            raise KitError("the credential has no email or password")
        try:
            return self._sign_in()
        except Outcome as outcome:
            self.failed_sign_in = outcome
            raise

    def _sign_in(self) -> str:
        lock = self.totp.held() if self.totp else contextlib.nullcontext()
        with lock:
            self.sign_ins += 1
            answer = self._json_post(
                "/api/v1/account/login",
                {"email": self.user["email"], "password": self.user["password"]},
            )
            self._expect(answer, 200, "sign-in", credential=True)
            body = answer.obj("sign-in")
            asks = body.get("second_factor_required") is True
            if asks and not self.totp:
                raise self._refused(
                    "it asks for a two-step code, and no TOTP secret is set"
                )
            if self.totp and not asks:
                raise self._fault(
                    "a TOTP secret is set, but sign-in didn't ask for a code"
                )
            if asks:
                if self.session_cookie() is not None:
                    raise self._fault("the password alone set a session cookie")
                self.note(
                    "password OK; the code step was asked for, with no session yet"
                )
                body = self._second_step()
        identity = (
            (body.get("identity") or {}).get("id") if isinstance(body, dict) else None
        )
        if not identity:
            raise self._fault("sign-in answered no identity id")
        if self.session_cookie() is None:
            raise self._fault(f"sign-in set no {self.cookie_name} cookie")
        self.identity = str(identity)
        self.signed_out = False
        self.note("sign-in OK")
        return self.identity

    def _second_step(self) -> dict:
        answer = self._json_post(
            "/api/v1/account/login/second-factor",
            {"method": "totp", "code": self.totp.next_code()},
        )
        self._expect(answer, 200, "the code step", credential=True)
        body = answer.obj("the code step")
        if body.get("signed_in_with") != "totp":
            raise self._fault(
                "the code step didn't say it signed in with the authenticator"
            )
        if self.http.cookie(f"{self.cookie_name}_challenge", self.issuer) is not None:
            raise self._fault("the code step left the challenge cookie")
        self.note("second step OK (a TOTP code)")
        return body

    def session_valid(self, cookie_value: str) -> bool:
        """Whether slauth takes this session cookie value."""
        pair = f"{self.cookie_name}={cookie_value}"
        headers = {"Accept": "application/json", "Cookie": Secret(pair, [self.issuer])}
        answer = self._send("GET", "/api/v1/account/session", headers=headers)
        if answer.status in (401, 403):
            return False
        self._expect(answer, 200, "GET /api/v1/account/session")
        return bool((answer.obj("the session").get("identity") or {}).get("id"))

    # Authorize.

    def _consent_flow(self, url: str) -> str | None:
        parts = urllib.parse.urlsplit(url)
        if origin_of(url) != self.origin or parts.path != "/consent":
            return None
        flow = _query(url).get("flow")
        if flow and len(flow) > 1:
            raise Failed("the consent screen's URL names more than one flow")
        return flow[0] if flow else None

    def consent_data(self, flow: str) -> dict:
        answer = self._send(
            "GET",
            "/api/v1/oauth/consent?" + urllib.parse.urlencode({"flow": flow}),
            headers={"Accept": "application/json"},
        )
        self._expect(answer, 200, "GET /api/v1/oauth/consent")
        return answer.obj("the consent screen")

    def accept_consent(self, flow: str) -> str:
        answer = self._json_post("/api/v1/oauth/consent/accept", {"flow": flow})
        self._expect(answer, 200, "POST /api/v1/oauth/consent/accept")
        target = answer.obj("the consent answer").get("redirect_to")
        if not isinstance(target, str) or not target:
            raise self._fault("the consent answer names no redirect")
        return urllib.parse.urljoin(self.issuer + "/", target)

    def check_own_app_consent(self, data: dict, client: str, redirect: str) -> None:
        """The own-app screen a first-party client on a screened redirect gets."""
        if data.get("client_id") != client:
            raise Failed(f"the consent screen names another client than {client}")
        email = str(self.user.get("email", "")).lower()
        if str(data.get("signed_in_as") or "").lower() != email:
            raise Failed(
                "the consent screen is not the own-app one for this user (signed_in_as)"
            )
        host = host_of(redirect)
        hosts = data.get("redirect_hosts")
        if hosts != [host]:
            count = len(hosts) if isinstance(hosts, list) else 0
            raise Failed(
                f"the consent screen names {count} redirect host(s), not just {host}"
            )

    def check_connector_consent(
        self, data: dict, client: str, app: str | None, scope
    ) -> None:
        """3.3's validator: the connector, its kind and app, the loopback among its
        redirect hosts, and no scope beyond the request."""
        if data.get("client_id") != client:
            raise Failed(f"the consent screen names another client than {client}")
        if data.get("client_kind") != "registered":
            raise Failed(
                f"the consent screen's client kind is {_safe_word(data.get('client_kind'))}"
            )
        if app is not None and data.get("app_id") != app:
            raise Failed(
                f"the consent screen is for app {_safe_word(data.get('app_id'))}, not {app}"
            )
        hosts = data.get("redirect_hosts") or []
        if "127.0.0.1" not in hosts:
            raise Failed(
                "the consent screen doesn't list the loopback among its redirect hosts"
            )
        shown = {s.get("id") for s in data.get("scopes") or [] if isinstance(s, dict)}
        extra = shown - set(scope)
        if extra:
            raise Failed(
                f"the consent screen shows {len(extra)} scope(s) beyond the request"
            )

    def authorize(
        self,
        client: str,
        redirect: str,
        *,
        scope: str,
        resource: str | None = None,
        audience: str | None = None,
        prompt: str | None = None,
        consent=None,
    ) -> tuple[str, str]:
        """Authorization Code + PKCE through slauth's redirects, with the session in the jar,
        up to the redirect, which is read from `Location` and never connected to. A consent
        screen is handed to `consent(data)` (it raises to refuse), then accepted; without
        it, a consent screen is a FAIL. Returns (code, verifier)."""
        verifier, challenge = make_pkce(self.redactor)
        state = secrets.token_urlsafe(24)
        params = {
            "client_id": client,
            "response_type": "code",
            "scope": scope,
            "redirect_uri": redirect,
            "state": state,
            "code_challenge": challenge,
            "code_challenge_method": "S256",
        }
        if resource:
            params["resource"] = resource
        if audience:
            params["audience"] = audience
        if prompt:
            params["prompt"] = prompt
        url = f"{self.issuer}/oauth2/auth?" + urllib.parse.urlencode(params)
        for hop in range(REDIRECT_HOPS):
            route = route_of(url)
            refused = f"authorize: {route} answered {{status}}, not a redirect"
            url = self._hop(url, f"GET {route}", refused).location
            flow = self._consent_flow(url)
            if flow is not None:
                if consent is None:
                    raise Failed(
                        f"{client} reached the consent screen; a first-party web client is silent"
                    )
                consent(self.consent_data(flow))
                url = self.accept_consent(flow)
            if same_endpoint(url, redirect):
                query = _query(url)
                for code in query.get("code", ()):
                    self.redactor.secret(code)
                if "error" in query:
                    raise Failed(
                        f"slauth refused the request: {_safe_word(query['error'][0])}"
                    )
                # Each value once: a repeated one may be read as either (RFC 6749 3.1).
                if query.get("state") != [state]:
                    raise Failed("state mismatch on the redirect")
                issued_by = [iss.rstrip("/") for iss in query.get("iss", ())]
                if issued_by not in ([], [self.issuer]):
                    raise Failed("the redirect's iss isn't the issuer")
                if not any(query.get("code", ())):
                    raise Failed("the redirect carries no code")
                if len(query["code"]) > 1:
                    raise Failed("the redirect carries more than one code")
                self.note(
                    f"authorize redirected to the callback with a code after {hop + 1} hops"
                )
                return query["code"][0], verifier
            if origin_of(url) != self.origin:
                raise Failed(
                    f"authorize redirected to {host_of(url)}, not the redirect"
                )
            self._landing(url)
        raise Failed(f"authorize didn't reach the redirect within {REDIRECT_HOPS} hops")

    def token_request(
        self, form: dict, *, origin: str | None = None
    ) -> tuple[int, dict, Response]:
        """One POST /oauth2/token: (status, JSON body or {}, the answer)."""
        headers = {"Accept": "application/json"}
        if origin:
            headers["Origin"] = origin
        answer = self._send("POST", "/oauth2/token", form=form, headers=headers)
        body = answer.json()
        if isinstance(body, dict):
            for key in ("access_token", "refresh_token", "id_token"):
                self.redactor.secret(body.get(key))
        return answer.status, body if isinstance(body, dict) else {}, answer

    def exchange(
        self, client: str, redirect: str, code: str, verifier: str, *, origin=None
    ) -> dict:
        """The code for tokens; with `origin`, the answer must carry its CORS header."""
        body, answer = self._exchange(client, redirect, code, verifier, origin=origin)
        self._check_cors(answer, origin)
        return body

    def _exchange(
        self, client: str, redirect: str, code: str, verifier: str, *, origin=None
    ) -> tuple[dict, Response]:
        status, body, answer = self.token_request(
            {
                "grant_type": "authorization_code",
                "code": code,
                "redirect_uri": redirect,
                "client_id": client,
                "code_verifier": verifier,
            },
            origin=origin,
        )
        if status != 200:
            self._table(answer, "the token exchange")
            raise Failed(
                f"the token exchange: {status} {_safe_word(body.get('error'))}"
            )
        return body, answer

    @staticmethod
    def _check_cors(answer: Response, origin: str | None) -> None:
        if origin and answer.header("access-control-allow-origin") != origin:
            raise Failed(
                f"the token response lacks CORS allow-origin for {host_of(origin)}"
            )

    def _token_set(
        self, client, redirect, resource, body: dict, cors_origin
    ) -> TokenSet:
        """What the answer issued, bound, with whatever claims parse. It never refuses:
        the caller tracks the tokens for cleanup first, then `_check_shape` and the
        claim checks judge them."""

        def parts(name):
            try:
                return jwt_parts(body.get(name))
            except ValueError:
                return {}, {}

        def bind(name, *origins):
            value = body.get(name)
            return (
                self.bound(value, *origins)
                if isinstance(value, str) and value
                else None
            )

        header, claims = parts("access_token")
        lifetime = body.get("expires_in")
        # A malformed lifetime (not a number, a bool, huge, NaN) is read as 15 minutes:
        # this must never raise before the tokens are tracked for cleanup.
        if not (
            isinstance(lifetime, (int, float))
            and not isinstance(lifetime, bool)
            and 0 < lifetime <= 366 * 86400
        ):
            lifetime = 900
        origins = [resource] if resource else []
        if resource and self.moved and origin_of(resource) == self.moved[0]:
            origins.append(self.moved[1])  # the same app, where --url reaches it
        scope = body.get("scope")
        if not isinstance(scope, str):
            scope = claims.get("scope") if isinstance(claims.get("scope"), str) else ""
        return TokenSet(
            client=client,
            redirect=redirect,
            resource=resource,
            access=bind("access_token", *origins),
            id_token=bind("id_token", *origins),
            refresh=bind("refresh_token"),
            claims=claims,
            header=header,
            id_claims=parts("id_token")[1],
            scope=set(scope.split()),
            expires_at=self.clock.now() + float(lifetime),
            cors_origin=cors_origin,
        )

    def _issued(self, client, redirect, resource, body: dict, cors_origin) -> TokenSet:
        """The answer's tokens, tracked for cleanup (`flows`) the moment the server
        returns them, before anything about them is checked."""
        tokens = self._token_set(client, redirect, resource, body, cors_origin)
        self.flows.append(tokens)
        return tokens

    def _check_shape(self, body: dict) -> None:
        """An access token that is a JWT, and an ID token that is one when it is sent."""
        if not body.get("access_token"):
            raise self._fault("the token response has no access_token")
        for name, what in (("access_token", "access token"), ("id_token", "ID token")):
            if body.get(name):
                try:
                    jwt_parts(body[name])
                except ValueError:
                    raise self._fault(f"the {what} isn't a JWT") from None

    def _check_claims(
        self, tokens: TokenSet, client: str, audience: str | None
    ) -> None:
        claims = tokens.claims
        if claims.get("sub") != self.identity:
            raise Failed("the access token's sub isn't the signed-in identity")
        if str(claims.get("iss", "")).rstrip("/") != self.issuer:
            raise Failed("the access token's iss isn't the issuer")
        if claims.get("client_id") != client:
            raise Failed(f"the access token's client_id isn't {client}")
        if tokens.header.get("typ") != "at+jwt":
            raise self._fault("the access token's typ isn't at+jwt")
        if audience is not None:
            aud = claims.get("aud")
            if audience not in (aud if isinstance(aud, list) else [aud]):
                raise Failed(f"the access token's aud doesn't hold {audience}")

    def authorize_token(
        self,
        client: str,
        redirect: str,
        resource: str | None,
        scope: str,
        *,
        audience: str | None = None,
        audience_param: str | None = None,
        cors_origin: str | None = None,
    ) -> TokenSet:
        """The token shape: a first-party public client. A screened redirect (a custom
        scheme or a loopback IP) takes the own-app consent screen, accepted as the SPA does;
        slauth never skips that screen (AD-170), so a code without it is slauth's fault, and
        isn't exchanged. A web redirect is silent, and its exchange carries the redirect's
        Origin, whose CORS answer is checked. `audience` is what `aud` must hold."""
        self.sign_in()
        screened, shown = is_screened(redirect), []
        if cors_origin is None and not screened:
            cors_origin = origin_of(redirect)

        def consent(data):
            shown.append(True)
            self.check_own_app_consent(data, client, redirect)
            self.note(f"own-app consent screen for {client} accepted")

        code, verifier = self.authorize(
            client,
            redirect,
            scope=scope,
            resource=resource,
            audience=audience_param,
            consent=consent if screened else None,
        )
        if screened and not shown:
            raise self._fault(
                f"{client} reached the callback without the consent screen"
            )
        body, answer = self._exchange(
            client, redirect, code, verifier, origin=cors_origin
        )
        tokens = self._issued(client, redirect, resource, body, cors_origin)
        self._check_cors(answer, cors_origin)
        self._check_shape(body)
        if not tokens.id_token and "openid" in scope.split():
            raise self._fault("the token response has no id_token")
        if "offline_access" in scope.split() and not tokens.refresh:
            raise self._fault("the token response has no refresh_token")
        self._check_claims(tokens, client, audience)
        tokens.checked = True
        return tokens

    def authorize_connector(
        self,
        client: str,
        resource: str,
        scope: str,
        *,
        app: str | None = None,
        port: int | None = None,
    ) -> TokenSet:
        """The connector shape (3.3): the app's registry connector on a loopback redirect
        nothing listens on, `resource` never `audience`, no offline_access. Its consent
        screen is validated, then accepted; the token is checked: sub, aud the resource,
        client_id, the scope the request, and no refresh token."""
        if "offline_access" in scope.split():
            raise KitError("a connector flow never asks for offline_access")
        self.sign_in()
        redirect = f"http://127.0.0.1:{port or 53600 + secrets.randbelow(300)}/callback"

        connection = (client, resource)  # its audience is the MCP resource

        def consent(data):
            self.check_connector_consent(data, client, app, scope.split())
            # Accepted next, so tracked now: a lost answer, or an exchange that raises,
            # still leaves a remembered consent for cleanup to disconnect.
            if connection not in self.connectors:
                self.connectors.append(connection)

        code, verifier = self.authorize(
            client, redirect, scope=scope, resource=resource, consent=consent
        )
        if connection not in self.connectors:  # a code without a consent screen
            self.connectors.append(connection)
        body, _ = self._exchange(client, redirect, code, verifier)
        tokens = self._issued(client, redirect, resource, body, None)
        if tokens.refresh:
            raise Failed("a connector token came with a refresh token")
        self._check_shape(body)
        self._check_claims(tokens, client, None)
        aud = tokens.claims.get("aud")
        if (aud if isinstance(aud, list) else [aud]) != [resource]:
            raise Failed("the connector token's aud isn't the MCP resource")
        token_scope = tokens.claims.get("scope")
        if not isinstance(token_scope, str) or set(token_scope.split()) != set(
            scope.split()
        ):
            raise Failed("the connector token's scope isn't the capped request")
        tokens.checked = True
        return tokens

    def refresh_grant(self, client: str, refresh: Secret, *, origin=None):
        """One raw refresh_token grant: (status, JSON body)."""
        return self._refresh_grant(client, refresh, origin)[:2]

    def _refresh_grant(self, client: str, refresh: Secret, origin):
        form = {
            "grant_type": "refresh_token",
            "refresh_token": refresh.value,
            "client_id": client,
        }
        return self.token_request(form, origin=origin)

    def refresh(self, tokens: TokenSet | None = None) -> TokenSet:
        """One refresh: rotated, the same subject and scope, and with the flow's Origin the
        answer carries its CORS header too. The TokenSet is updated."""
        tokens = tokens or next(
            (t for t in reversed(self.flows) if t.refresh and t.checked), None
        )
        if tokens is None or tokens.refresh is None:
            raise KitError("a refresh needs a flow with a refresh token")
        status, body, answer = self._refresh_grant(
            tokens.client, tokens.refresh, tokens.cors_origin
        )
        if status != 200:
            if status == 429:
                raise NotRun("the refresh: 429", code="limited")
            if status >= 500:
                raise self._fault(f"the refresh: {status}")
            raise Failed(f"the refresh: {status} {_safe_word(body.get('error'))}")
        old = tokens.refresh
        fresh = self._token_set(
            tokens.client, tokens.redirect, tokens.resource, body, tokens.cors_origin
        )
        if fresh.refresh is not None:
            # The successor is tracked first: cleanup revokes it, whatever the checks find.
            tokens.refresh = fresh.refresh
        tokens.checked = False  # until the successor passes its checks, below
        self._check_cors(answer, tokens.cors_origin)
        self._check_shape(body)
        if fresh.refresh is None or fresh.refresh.value == old.value:
            raise self._fault("the refresh didn't rotate the refresh token")
        if fresh.claims.get("sub") != tokens.claims.get("sub"):
            raise self._fault("the refreshed token names another subject")
        if fresh.scope != tokens.scope:
            raise self._fault("the refreshed token's scope isn't the grant's")
        for field in (
            "access",
            "id_token",
            "refresh",
            "claims",
            "header",
            "id_claims",
            "expires_at",
        ):
            setattr(tokens, field, getattr(fresh, field) or getattr(tokens, field))
        tokens.checked = True
        return tokens

    def keep_alive(self, tokens: TokenSet) -> bool:
        """Refresh when less than two minutes are left. True if it refreshed."""
        if (
            tokens.refresh is None
            or tokens.expires_at - self.clock.now() > TOKEN_REFRESH_MARGIN
        ):
            return False
        self.refresh(tokens)
        return True

    def revoke_token(self, client: str, token: Secret) -> int:
        answer = self._send(
            "POST",
            "/oauth2/revoke",
            form={"token": token.value, "client_id": client},
            headers={"Accept": "application/json"},
        )
        return answer.status

    def revoke(self, tokens: TokenSet) -> None:
        """RFC 7009, then the control: the revoked refresh token is refused."""
        if not tokens.live:
            return
        status = self.revoke_token(tokens.client, tokens.refresh)
        if status == 429:
            raise NotRun("the revocation: 429 (rate limited)", code="limited")
        if status != 200:
            raise self._fault(f"the revocation answered {status}")
        status, body = self.refresh_grant(
            tokens.client, tokens.refresh, origin=tokens.cors_origin
        )
        if status == 429:
            raise NotRun("the revocation's control: 429 (rate limited)", code="limited")
        if not (status == 400 and body.get("error") == "invalid_grant"):
            raise self._fault("a revoked refresh token still works")
        tokens.revoked = True

    def _delete(self, route: str, ident: str) -> None:
        """DELETE `route` with `{...}` its one id, as the SPA sends it."""
        path = re.sub(r"\{\w+\}", urllib.parse.quote(ident, safe=""), route)
        headers = {"Origin": self.issuer, "Accept": "application/json"}
        answer = self._send("DELETE", path, headers=headers, route=route)
        self._expect(answer, 200, f"DELETE {route}")

    def disconnect(self, client: str, audience: str) -> None:
        """Connected apps' disconnect of one connection, by client id and audience: its
        consent and its tokens (a registered client's whole, as slauth does)."""
        route = "/api/v1/oauth/connected-apps"
        query = urllib.parse.urlencode({"client_id": client, "audience": audience})
        headers = {"Origin": self.issuer, "Accept": "application/json"}
        answer = self._send("DELETE", f"{route}?{query}", headers=headers, route=route)
        self._expect(answer, 200, f"DELETE {route}")
        if (client, audience) in self.connectors:
            self.connectors.remove((client, audience))

    def not_admin(self) -> None:
        """`GET /api/v1/admin/whoami` must answer `admin: false`."""
        answer = self._send(
            "GET",
            "/api/v1/admin/whoami",
            headers={
                "Origin": self.issuer,
                "Sec-Fetch-Site": "same-origin",
                "Accept": "application/json",
            },
        )
        self._expect(answer, 200, "GET /api/v1/admin/whoami")
        if answer.obj("whoami").get("admin") is not False:
            raise Failed("the smoke user is an admin: it must never be one")

    def sign_out(self) -> None:
        """The account API's logout, then the control: the old cookie is refused."""
        before = self.session_cookie()
        if before is None:
            self.signed_out = True
            return
        answer = self._json_post("/api/v1/account/logout", {})
        self._expect(answer, 200, "POST /api/v1/account/logout")
        self.signed_out = True
        if self.session_valid(before):
            raise self._fault("the session cookie still works after sign-out")

    def pat_valid(self, pat: Secret) -> bool:
        answer = self._send(
            "POST",
            "/api/v1/pat/validate",
            bearer=pat,
            headers={"Accept": "application/json"},
        )
        if answer.status in (401, 403):
            return False
        self._expect(answer, 200, "POST /api/v1/pat/validate")
        return answer.obj("PAT validation").get("valid") is True

    def mint_pat(self, name: str) -> tuple[str, Secret]:
        """A PAT for this user (needs a sign-in within 15 minutes): (id, the token). The
        request has CLEANUP_BUDGET at least, whatever is left of the setup's: slauth may
        be committing the token. When no usable answer says whether it did, the outcome
        names the token for a person to revoke."""
        self.sign_in()
        self.http.time_left(CLEANUP_BUDGET)  # past the budget: nothing is minted
        lost, answer = self.http.lost, None
        try:
            with self.http.within(CLEANUP_BUDGET, extend=True):
                answer = self._json_post("/api/v1/pat", {"name": name})
            self._expect(answer, (200, 201), "POST /api/v1/pat")
            body = answer.obj("the PAT answer")
            if not body.get("token") or not body.get("id"):
                raise self._fault("the PAT answer has no token")
        except Outcome as error:
            if answer is None:
                maybe = self.http.lost > lost  # else it was never sent
            else:
                maybe = answer.status < 300 or answer.status >= 500
            if maybe:
                error.detail += (
                    f"; a token named {name} may exist: revoke it by hand on slauth's "
                    f"/tokens page ({self.issuer}) before --setup runs again"
                )
            raise
        return str(body["id"]), self.bound(body["token"])

    def revoke_pat(self, pat_id: str) -> None:
        self._delete("/api/v1/pat/{id}", pat_id)

    def follow_app_login(self, login_url: str) -> dict:
        """The session shape: from the app's own login URL, through slauth's silent grant,
        to the app's callback and the page after it, with one cookie jar. Returns what the
        app asked slauth for, so a smoke checks the deployed config exactly: `asked`
        (client_id, redirect_uri, resource, scope, audience, prompt: one string each, blank
        when sent blank) and `params` (every parameter, name -> its values), and the final
        `status`. Every value but `asked`'s, response_type, response_mode and
        code_challenge_method is redacted from the output. `resource` and `audience`
        may be repeated, and slauth reads each value: `asked` then holds the different
        ones, joined by a space. Another of `asked`'s keys repeated, a consent screen, an
        error on the redirect, or a hop off the allowlist is a FAIL."""
        self.sign_in()
        answer = self._app_get(login_url)
        if not answer.is_redirect or origin_of(answer.location) != self.origin:
            raise Failed(
                f"the app's login answered {answer.status}, not a redirect to slauth"
            )
        params = _query(answer.location)
        keys = ("client_id", "redirect_uri", "resource", "scope", "audience", "prompt")
        plain = (*keys, "response_type", "response_mode", "code_challenge_method")
        for key, values in params.items():
            if key not in plain:  # state, nonce, id_token_hint, or one nobody knows
                for value in values:
                    self.redactor.secret(value)
        asked = {}
        for key in keys:
            values = list(dict.fromkeys(params.get(key, ())))
            if key not in ("resource", "audience") and len(params.get(key, ())) > 1:
                raise Failed(f"the app's authorize request repeats {key}")
            if values:
                asked[key] = " ".join(values)
        redirect = asked.get("redirect_uri") or "\0"
        url = answer.location
        for _ in range(REDIRECT_HOPS):
            if origin_of(url) == self.origin:
                if self._consent_flow(url) is not None:
                    raise Failed(
                        "the app's sign-in reached the consent screen; a first-party web client is silent"
                    )
                self._landing(url)
                refused = "slauth answered the app's authorize with {status}"
                url = self._hop(url, "authorize", refused).location
                error = _query(url).get("error")
                if same_endpoint(url, redirect) and error:
                    raise Failed(
                        f"slauth refused the app's request: {_safe_word(error[0])}"
                    )
                continue
            if origin_of(url) not in self.http.allow:
                raise Failed(
                    f"the sign-in went to {host_of(url) or 'another scheme'}, which isn't on the allowlist"
                )
            answer = self._app_get(url)
            if not answer.is_redirect:
                if answer.status >= 400:
                    raise Failed(f"the app's sign-in ended at {answer.status}")
                return {"asked": asked, "status": answer.status, "params": params}
            url = answer.location
        raise Failed(f"the app's sign-in didn't settle within {REDIRECT_HOPS} hops")

    def _app_get(self, url: str) -> Response:
        """A GET of the app's sign-in hops: no answer is a FAIL, a 429 NOTRUN."""
        try:
            answer = self.http.request("GET", url, headers={"Accept": "text/html"})
        except Unreachable as error:
            raise Failed(f"{host_of(url)}: {error.kind}") from None
        if answer.status == 429:
            raise _limited(answer, "the app's sign-in")
        return answer


# --- MCP over HTTP ------------------------------------------------------------------------


class Mcp:
    """JSON-RPC over streamable HTTP with a bearer: `initialize`, `tools` (whole tool
    objects) or `tools_list` (their names), `call`. A tool result with `isError` fails,
    unless the call asks to classify it (`check=False`)."""

    def __init__(self, run, url: str, token: Secret, *, protocol: str = "2025-06-18"):
        self.run = run
        self.url = url
        self.token = token
        self.protocol = protocol
        self.session_id: str | None = None
        self._next = 0

    def rpc(
        self,
        method: str,
        params=None,
        *,
        notify: bool = False,
        timeout: float | None = None,
    ):
        """One message, and its result. `timeout` is `run.call`'s."""
        self._next += 1
        message = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            message["params"] = params
        if not notify:
            message["id"] = self._next
        headers = {
            "Accept": "application/json, text/event-stream",
            "MCP-Protocol-Version": self.protocol,
        }
        if self.session_id:
            headers["Mcp-Session-Id"] = self.session_id
        answer = self.run.call(
            "POST",
            self.url,
            bearer=self.token,
            json=message,
            headers=headers,
            origin=False,
            timeout=timeout,
        )
        if notify:
            self.run.expect(answer, 200, 202, 204, what=f"MCP {method}")
            return None
        self.run.expect(answer, 200, what=f"MCP {method}")
        session = answer.header("Mcp-Session-Id")
        if session:
            self.session_id = session
            self.run.redactor.secret(session)
        reply = _mcp_reply(answer)
        if not isinstance(reply, dict):
            raise Failed(f"MCP {method}: the answer isn't a JSON-RPC message")
        if "error" in reply:
            code = (reply.get("error") or {}).get("code")
            raise Failed(
                f"MCP {method}: JSON-RPC error {code if isinstance(code, int) else '?'}"
            )
        result = reply.get("result")
        if not isinstance(result, dict):
            raise Failed(f"MCP {method}: no result")
        return result

    def initialize(self) -> dict:
        result = self.rpc(
            "initialize",
            {
                "protocolVersion": self.protocol,
                "capabilities": {},
                "clientInfo": {"name": "slsmoke", "version": KIT_VERSION},
            },
        )
        self.rpc("notifications/initialized", notify=True)
        return result

    def tools(self) -> list[dict]:
        """tools/list's tools, each as the server describes it."""
        tools = self.rpc("tools/list", {}).get("tools")
        if not isinstance(tools, list):
            raise Failed("MCP tools/list: no tools list")
        return [t for t in tools if isinstance(t, dict)]

    def tools_list(self) -> list[str]:
        return [t.get("name") for t in self.tools()]

    def call(
        self,
        name: str,
        arguments=None,
        *,
        check: bool = True,
        timeout: float | None = None,
    ) -> dict:
        """One tools/call's result. A JSON-RPC error always fails. So does a result with
        `isError`, unless `check=False` returns it for the app to classify (a rate limit
        isn't a fault). Its text is the server's: print it only through
        `slsmoke.safe_word`, or as the app's own words for a text it knows. `timeout` is
        `run.call`'s, for a tool that answers only when its work is done."""
        params = {"name": name, "arguments": arguments or {}}
        result = self.rpc("tools/call", params, timeout=timeout)
        if check and result.get("isError"):
            raise Failed(f"MCP tools/call {name}: isError")
        return result

    @staticmethod
    def structured(result: dict) -> dict:
        """A tool result's structured content, or its first text block parsed as JSON."""
        if isinstance(result.get("structuredContent"), dict):
            return result["structuredContent"]
        for block in result.get("content") or []:
            if isinstance(block, dict) and block.get("type") == "text":
                try:
                    value = json.loads(block.get("text") or "")
                except ValueError:
                    continue
                if isinstance(value, dict):
                    return value
        return {}


def _mcp_reply(answer: Response):
    if "text/event-stream" in answer.header("Content-Type"):
        for line in answer.body.decode("utf-8", "replace").splitlines():
            if line.startswith("data:"):
                try:
                    value = json.loads(line[5:].strip())
                except ValueError:
                    continue
                if isinstance(value, dict) and ("result" in value or "error" in value):
                    return value
        return None
    return answer.json()


# --- credentials --------------------------------------------------------------------------


class CredentialSource:
    """Where the smoke user's credential comes from. `load(env)` returns the environment's
    fields (a sub-table such as `mfa` as a nested dict); `update(env, fields, table=None)`
    writes fields back. A source that overrides `update` can write, unless it sets
    `writable = False`; `--setup` refuses one that can't."""

    writable: bool | None = None
    name = "credential source"

    def load(self, env: str) -> dict:
        raise NotImplementedError

    def update(self, env: str, fields: dict, table: str | None = None) -> None:
        raise KitError(f"the {self.name} is read-only")

    def can_write(self) -> bool:
        if self.writable is not None:
            return self.writable
        return type(self).update is not CredentialSource.update


class StdinCredential(CredentialSource):
    """One JSON object on stdin, read once: the credential for the environment named.
    Read-only (slauth's e2e run against its own stack uses it)."""

    writable = False
    name = "credential on stdin"

    def __init__(self, stream=None):
        self.stream = stream if stream is not None else sys.stdin
        self._value = None

    def load(self, env: str) -> dict:
        if self._value is None:
            try:
                value = json.loads(self.stream.read())
            except ValueError:
                value = None
            if not isinstance(value, dict):
                raise KitError("--credential-stdin: stdin isn't one JSON object")
            self._value = value
        return dict(self._value)


class EnvCredential(CredentialSource):
    """SMOKE_EMAIL and SMOKE_PASSWORD, for `local` only. Read-only."""

    writable = False
    name = "SMOKE_EMAIL and SMOKE_PASSWORD"

    def __init__(self, environ=None):
        self.environ = environ if environ is not None else os.environ

    def load(self, env: str) -> dict:
        if env != "local":
            raise KitError("SMOKE_EMAIL and SMOKE_PASSWORD stand in for `local` only")
        return {
            "email": self.environ.get("SMOKE_EMAIL", ""),
            "password": self.environ.get("SMOKE_PASSWORD", ""),
        }


_TOML_KEY = r"[A-Za-z0-9_-]+"
_TOML_BASIC = (
    r'"(?:[^"\\\x00-\x1f\x7f]|\\(?:["\\bfnrt]|u[0-9A-Fa-f]{4}|U[0-9A-Fa-f]{8}))*"'
)
_TOML_LITERAL = r"'[^'\x00-\x08\x0a-\x1f\x7f]*'"
_TOML_DATE = r"\d{4}-\d{2}-\d{2}"
_TOML_COMMENT = r"(?:[ \t]*#[^\x00-\x08\x0a-\x1f\x7f]*)?"
_LINE_HEADER = re.compile(rf"^[ \t]*\[({_TOML_KEY})(?:\.(mfa))?\]{_TOML_COMMENT}$")
_LINE_KEY = re.compile(
    rf"^[ \t]*({_TOML_KEY})[ \t]*=[ \t]*({_TOML_BASIC}|{_TOML_LITERAL}|{_TOML_DATE})({_TOML_COMMENT})$"
)
_LINE_SKIP = re.compile(rf"^[ \t]*{_TOML_COMMENT}$")


def check_restricted_toml(text: str) -> list[tuple[str, int, str | None, str | None]]:
    """The smoke-users grammar, line by line: comments, `[env]` and `[env.mfa]` headers,
    bare keys with a one-line basic or literal string or a date. Returns the lines as
    (kind, number, table, key); a KitError names the first other line by number only."""
    lines = []
    table = None
    for number, line in enumerate(text.split("\n"), start=1):
        line = line.rstrip("\r")
        if _LINE_SKIP.match(line):
            lines.append(("skip", number, table, None))
            continue
        header = _LINE_HEADER.match(line)
        if header:
            table = header.group(1) + (f".{header.group(2)}" if header.group(2) else "")
            lines.append(("header", number, table, None))
            continue
        key = _LINE_KEY.match(line)
        if key and table is not None:
            lines.append(("key", number, table, key.group(1)))
            continue
        raise KitError(
            f"smoke-users.toml line {number}: not in the kit's grammar (comments, [env] and "
            "[env.mfa] headers, bare keys with a one-line string or a date)"
        )
    return lines


def _plain(value):
    """A TOML date as its ISO text; anything else as it is."""
    return value.isoformat() if isinstance(value, datetime.date) else value


def _toml_string(value: str) -> str:
    out = []
    for char in value:
        if char in ('"', "\\"):
            out.append("\\" + char)
        elif ord(char) < 0x20 or ord(char) == 0x7F:
            out.append(f"\\u{ord(char):04x}")
        else:
            out.append(char)
    return '"' + "".join(out) + '"'


class SmokeUsersFile(CredentialSource):
    """`smoke-users.toml` at the main checkout's root (one per repo, git-ignored, synced by
    envsecrets from the main checkout). Every read and write opens the file and checks the
    opened file: regular, owned by this user, mode 0600 exactly, else exit 2 with the fix.
    Writes change one key line inside its table, re-parse, check every other field is
    unchanged, and replace the file through a 0600 temporary file, under an exclusive
    lock on it. It never writes `password`."""

    name = "smoke-users.toml"

    def __init__(self, path=None, *, main_checkout=None, environ=None):
        self.path = Path(path) if path else None
        self.main_checkout = Path(main_checkout) if main_checkout else None
        self.environ = environ if environ is not None else os.environ

    def resolve(self, main_checkout) -> SmokeUsersFile:
        """Bind to the main checkout. SMOKE_USERS_FILE overrides the path: a
        `smoke-users.toml` under it, the one name each repo's ignore and deny rules match
        (as given and with its links resolved, so neither name escapes them)."""
        self.main_checkout = Path(main_checkout).resolve()
        override = self.environ.get("SMOKE_USERS_FILE")
        if override:
            candidate = Path(override).resolve()
            if not candidate.is_relative_to(self.main_checkout):
                raise KitError(
                    "SMOKE_USERS_FILE must name a file under the main checkout"
                )
            if {Path(override).name, candidate.name} != {"smoke-users.toml"}:
                raise KitError(
                    "SMOKE_USERS_FILE must name a file called smoke-users.toml (and not a "
                    "link to another name): the ignore and deny rules match only that name"
                )
            self.path = candidate
        elif self.path is None:
            self.path = self.main_checkout / "smoke-users.toml"
        return self

    def exists(self) -> bool:
        return self.path is not None and os.path.lexists(self.path)

    def _open(self, flags: int) -> int:
        if self.path is None:
            raise KitError("smoke-users.toml: no path (the main checkout wasn't found)")
        try:
            fd = os.open(self.path, flags | os.O_NOFOLLOW)
        except FileNotFoundError:
            raise KitError(
                f"no {self.path.name} in the main checkout. Create it private first: "
                f"install -m 600 /dev/null {self.path}"
            ) from None
        except OSError:
            raise KitError(
                f"{self.path.name} can't be opened as a regular file (a link?); replace it "
                "with a regular file: install -m 600 /dev/null <path>, then fill it"
            ) from None
        info = os.fstat(fd)
        problem = None
        if not stat.S_ISREG(info.st_mode):
            problem = "isn't a regular file"
        elif info.st_uid != os.getuid():
            problem = "isn't owned by you"
        elif stat.S_IMODE(info.st_mode) != 0o600:
            problem = f"has mode {stat.S_IMODE(info.st_mode):04o}, not 0600"
        if problem:
            os.close(fd)
            raise KitError(
                f"{self.path} {problem}. Fix: chown $(id -u) {self.path} && chmod 600 {self.path}"
            )
        return fd

    def _read(self) -> str:
        fd = self._open(os.O_RDONLY)
        with os.fdopen(fd, "rb") as handle:
            return self._decode(handle.read())

    def _decode(self, data: bytes) -> str:
        try:
            return data.decode("utf-8")
        except UnicodeDecodeError:
            raise KitError(f"{self.path.name} isn't UTF-8") from None

    @staticmethod
    def _parse(text: str) -> dict:
        check_restricted_toml(text)
        try:
            return tomllib.loads(text)
        except tomllib.TOMLDecodeError:
            raise KitError(
                "smoke-users.toml isn't valid TOML (a repeated key or table?)"
            ) from None

    def validate(self) -> dict:
        """The whole file parsed under the restricted grammar (`--setup` does this before
        it changes or mints anything)."""
        return self._parse(self._read())

    def load(self, env: str) -> dict:
        data = self.validate()
        table = data.get(env)
        if not isinstance(table, dict):
            raise KitError(f"{self.path.name} has no [{env}] table")
        return {k: _plain(v) for k, v in table.items()}

    def update(self, env: str, fields: dict, table: str | None = None) -> None:
        if "password" in fields:
            raise KitError("the kit never writes `password`")
        target = f"{env}.{table}" if table else env
        for key, value in fields.items():
            if not re.fullmatch(_TOML_KEY, key):
                raise KitError("a field name isn't a bare key")
            if not isinstance(value, (str, datetime.date)) or (
                isinstance(value, str) and "\n" in value
            ):
                raise KitError("a field value must be a one-line string or a date")
        while True:
            fd = self._open(os.O_RDWR)
            handle = os.fdopen(fd, "r+b")
            try:
                fcntl.flock(handle, fcntl.LOCK_EX)
                # The file may have been replaced while this waited: lock the current one.
                try:
                    current = os.stat(self.path, follow_symlinks=False)
                except FileNotFoundError:
                    current = None
                opened = os.fstat(handle.fileno())
                if current is None or (current.st_ino, current.st_dev) != (
                    opened.st_ino,
                    opened.st_dev,
                ):
                    continue
                text = self._decode(handle.read())
                before = self._parse(text)
                after_text = self._edit(text, target, fields)
                after = self._parse(after_text)
                expected = json.loads(json.dumps(before, default=str))
                node = expected
                for part in target.split("."):
                    node = node.setdefault(part, {})
                for key, value in fields.items():
                    node[key] = _plain(value)
                if json.loads(json.dumps(after, default=str)) != expected:
                    raise KitError(
                        "smoke-users.toml: the edit would change other fields; nothing written"
                    )
                self._replace(after_text)
                return
            finally:
                handle.close()

    @staticmethod
    def _edit(text: str, target: str, fields: dict) -> str:
        lines = text.split("\n")
        parsed = check_restricted_toml(text)
        rows = [row for row in parsed if row[2] == target]
        header = next((row for row in rows if row[0] == "header"), None)
        if header is None:
            raise KitError(f"smoke-users.toml has no [{target}] table to write into")
        for key, value in fields.items():
            rendered = (
                value.isoformat()
                if isinstance(value, datetime.date)
                else _toml_string(value)
            )
            existing = next(
                (row for row in rows if row[0] == "key" and row[3] == key), None
            )
            if existing is not None:
                index = existing[1] - 1
                match = _LINE_KEY.match(lines[index].rstrip("\r"))
                indent = re.match(r"^[ \t]*", lines[index]).group(0)
                lines[index] = f"{indent}{key} = {rendered}{match.group(3)}"
            else:
                keys = [row for row in rows if row[0] == "key"]
                after = (keys[-1] if keys else header)[1]
                lines.insert(after, f"{key} = {rendered}")
                parsed = check_restricted_toml("\n".join(lines))
                rows = [row for row in parsed if row[2] == target]
        return "\n".join(lines)

    def _replace(self, text: str) -> None:
        _atomic_write(self.path, text.encode("utf-8"))


def _sync(fd: int) -> None:
    if SYNC:
        os.fsync(fd)


def _atomic_write(path: Path, data: bytes, *, exclusive: bool = False) -> None:
    """A 0600 temporary file beside `path` (never through a link), synced, then renamed
    over it, or with `exclusive` linked into place (FileExistsError when `path` exists),
    so `path` is never seen empty or partial; the temporary file is always removed."""
    temp = path.with_name(f".{path.name}.{os.getpid()}.{secrets.token_hex(4)}.tmp")
    fd = os.open(temp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    try:
        with os.fdopen(fd, "wb") as handle:
            os.fchmod(handle.fileno(), 0o600)
            handle.write(data)
            handle.flush()
            _sync(handle.fileno())
        (os.link if exclusive else os.replace)(temp, path)
    finally:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(temp)
    with contextlib.suppress(OSError):
        dir_fd = os.open(path.parent, os.O_RDONLY)
        try:
            _sync(dir_fd)
        finally:
            os.close(dir_fd)


# --- the state: locks, records, incidents ---------------------------------------------


def _write_json(
    path: Path, value, redactor: Redactor, *, exclusive=False, limit=None
) -> None:
    """The one writer of the state (and of --json): every string through the redactor
    (no secret, URL path or query, journal values an app returned included), then
    atomic (`_atomic_write`). `exclusive` refuses an existing target (records are never
    overwritten by a new --record, and the deploy lock is one file)."""
    value = _redact_tree(value, redactor, limit)
    data = (json.dumps(value, indent=2, sort_keys=True) + "\n").encode()
    _atomic_write(path, data, exclusive=exclusive)


def _read_json(path: Path) -> dict | None:
    try:
        value = json.loads(path.read_text())
    except (OSError, ValueError):
        return None
    return value if isinstance(value, dict) else None


def _state_home(app_name: str) -> Path:
    """`~/.local/state/slsmoke/<app>`. The home is the password database's, not $HOME or
    $XDG_STATE_HOME: two sessions with different environments must see one deploy lock."""
    try:
        home = Path(pwd.getpwuid(os.getuid()).pw_dir)
    except KeyError:
        home = Path.home()
    return home / STATE_HOME / app_name


class StateDir:
    """Where the state lives: `path`, and `legacy`, the main checkout's `.smoke/` that kits
    1 to 5 wrote (None: `path` is itself a checkout's). What is in `legacy` is read, and
    changed where it is, but no new file is made there."""

    def __init__(self, path, legacy=None):
        self.path = Path(path)
        self.legacy = Path(legacy) if legacy else None

    def show(self, path: Path) -> str:
        """A state file's place, for a printed line: with `~` only where a shell's `~` is
        the same home."""
        if self.legacy and path.parent == self.path:
            tilde = self.path == Path.home() / STATE_HOME / self.path.name
            folder = f"~/{STATE_HOME}/{self.path.name}" if tilde else self.path
            return f"{folder}/{path.name}"
        return f".smoke/{path.name}"

    def _file(self, name: str) -> Path:
        """The file of that name, wherever it is; a new one's place is `path`."""
        path = self.path / name
        if self.legacy and not path.exists() and (self.legacy / name).exists():
            return self.legacy / name
        return path

    def ensure(self) -> Path:
        self.path.mkdir(mode=0o700, parents=True, exist_ok=True)
        return self.path

    @contextlib.contextmanager
    def run_lock(self, app: str, env: str):
        """One smoke per app and environment on this machine: a second run exits 2. The old
        directory's lock is taken too, where there is one: a kit 5 smoke holds that."""
        self.ensure()
        name = f"run-{app}-{env}.lock"
        fds = [os.open(self.path / name, os.O_RDWR | os.O_CREAT, 0o600)]
        try:
            if self.legacy:
                with contextlib.suppress(FileNotFoundError):
                    fds.append(os.open(self.legacy / name, os.O_RDONLY))
            try:
                for fd in fds:
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise KitError(
                    f"another smoke of {app} {env} holds the lock; wait for it"
                ) from None
            yield
        finally:
            for fd in fds:
                os.close(fd)

    # Deployment records.

    def _read_all(self, pattern: str) -> list[tuple[Path, dict]]:
        """Every readable file that matches, by name; `path`'s for a name in both."""
        files = {}
        for folder in (self.legacy, self.path):
            if folder:
                files.update((path.name, path) for path in folder.glob(pattern))
        found = ((files[name], _read_json(files[name])) for name in sorted(files))
        return [(path, value) for path, value in found if value]

    def records(self, env: str) -> list[tuple[Path, dict]]:
        found = [
            (path, record)
            for path, record in self._read_all(f"deploy-{env}-*.json")
            if record.get("environment") == env
        ]
        found.sort(key=lambda item: item[1].get("created_at", ""))
        return found

    def forced(self, env: str) -> list[tuple[Path, dict]]:
        """The records of forced scenarios that had no deployment record (`--feature`)."""
        found = [
            (path, record)
            for path, record in self._read_all(f"feature-{env}-*.json")
            if record.get("environment") == env and record.get("forced") is True
        ]
        found.sort(key=lambda item: item[1].get("created_at", ""))
        return found

    def record_path(self, record_id) -> Path:
        return self._file(f"{record_id}.json")

    def deploy_lock_path(self, env: str) -> Path:
        return self._file(f"deploy-{env}.lock")

    def failure_path(self, run_id) -> Path:
        return self._file(f"failure-{run_id}.json")

    def incident_path(self, incident_id) -> Path:
        return self._file(f"incident-{incident_id}.json")

    def incidents(self) -> list[tuple[Path, dict]]:
        return self._read_all("incident-*.json")


@dataclasses.dataclass
class Serving:
    """What serves an environment: its release tag, revision and image digest, whether
    the revision is ready, and when it was deployed (epoch). None for anything unknown.
    `digest` is the revision's own image; `deployed_digest` the image the service was told
    to deploy, which for a multi-platform image is the index that holds it."""

    tag: str | None = None
    revision: str | None = None
    digest: str | None = None
    ready: bool | None = None
    deployed_at: float | None = None
    why: str | None = None  # why the tag is unknown
    deployed_digest: str | None = None  # only while the template is the revision's
    generation: int | None = (
        None  # the service's; every change to it, traffic too, adds one
    )

    def as_record(self) -> dict:
        """What a deployment record holds. `deployed_digest` only when it tells more than
        `digest`: a kit 1 reader refuses a field it doesn't know, which is right for an
        image index (it would call its rollback safe) and needless for any other image.
        Never `generation`, which only compares two reads of one run."""
        value = dataclasses.asdict(self)
        del value["generation"]
        if self.deployed_digest in (None, self.digest):
            del value["deployed_digest"]
        return value

    @classmethod
    def from_record(cls, value: dict) -> Serving:
        """A record's, whichever kit wrote it: a field this kit doesn't know is ignored."""
        known = {field.name for field in dataclasses.fields(cls)}
        return cls(**{k: v for k, v in value.items() if k in known})


class CloudRun:
    """Reads a Cloud Run service through gcloud: the revision holding 100% in
    `status.traffic` (never `latestReadyRevisionName`), its image digest and readiness;
    the release tag is the one `v` tag the artifact `package` holds for that digest, and
    `version_url` (GET -> {"version": ...}), when given, must agree. Only an app with no
    digest at all (`VersionEndpoint`) goes by `/version` alone. Ambiguous means unknown.

    A release tag may name an image index (a build with provenance, or several platforms).
    Cloud Run runs the manifest inside it, which holds no tag, and gcloud doesn't link the
    two; the service's template still names the index. So a digest with no release tag goes
    by the template's, only while the template is known to be the serving revision's."""

    def __init__(
        self, service: str, *, region: str, project: str, package=None, version_url=None
    ):
        self.service = service
        self.region = region
        self.project = project
        self.package = package
        self.version_url = version_url

    def _gcloud(self, ops, *args):
        argv = ["gcloud", *args, "--project", self.project, "--format=json"]
        return _command_json(ops, argv, 120, "null")

    def revision(self, ops, name: str) -> dict | None:
        return self._gcloud(
            ops, "run", "revisions", "describe", name, "--region", self.region
        )

    def _images(self, ops, filter: str, fmt: str) -> list[list[str]]:
        """`gcloud artifacts docker images list` for `package`: each image's values, one
        per word (none when gcloud fails)."""
        result = ops.runner(
            ["gcloud", "artifacts", "docker", "images", "list", self.package]
            + ["--include-tags", filter, fmt, "--project", self.project],
            timeout=ops.time_left(120),
        )
        lines = result.stdout.splitlines() if result.code == 0 else ()
        return [re.split(r"[\s,;]+", line) for line in lines]

    def read(self, ops) -> Serving | None:
        service = self._gcloud(
            ops, "run", "services", "describe", self.service, "--region", self.region
        )
        if not isinstance(service, dict):
            return None
        traffic = (service.get("status") or {}).get("traffic") or []
        full = [t for t in traffic if t.get("percent") == 100 and t.get("revisionName")]
        if len(full) != 1:
            return Serving()
        name = full[0]["revisionName"]
        serving = Serving(
            revision=name,
            generation=(service.get("metadata") or {}).get("generation"),
        )
        revision = self.revision(ops, name)
        if isinstance(revision, dict):
            status = revision.get("status") or {}
            serving.digest = _digest_of(status.get("imageDigest") or "")
            serving.ready = _ready(revision)
            serving.deployed_at = _parse_time(
                (revision.get("metadata") or {}).get("creationTimestamp")
            )
        serving.deployed_digest = self._deployed_digest(service, name)
        serving.tag, serving.why = self.tag_of(
            ops, serving.digest, serving.deployed_digest
        )
        return serving

    def _deployed_digest(self, service: dict, revision: str) -> str | None:
        """The digest the service's template names for `package`, when that template is
        `revision`'s: the service's last change is observed, its configuration is ready
        (a template can fail before it makes a revision, and the latest created is then
        still the old one), that revision is the latest created and the latest ready, and
        a template that names its revision names this one. A failed deploy or candidate, or
        traffic moved to an older revision, leaves it unknown."""
        status = service.get("status") or {}
        generation = (service.get("metadata") or {}).get("generation")
        template = (service.get("spec") or {}).get("template") or {}
        named = (template.get("metadata") or {}).get("name")
        if (
            not self.package
            or generation is None
            or status.get("observedGeneration") != generation
            or not _ready(service, "ConfigurationsReady")
            or status.get("latestCreatedRevisionName") != revision
            or status.get("latestReadyRevisionName") != revision
            or (named and named != revision)
        ):
            return None
        containers = (template.get("spec") or {}).get("containers") or []
        # <repository>[:<tag>][@<digest>]; a sidecar's is another repository.
        reference = re.compile(re.escape(self.package) + r"(?::[\w.-]+)?(?:@(.+))?")
        found = [reference.fullmatch(c.get("image") or "") for c in containers]
        found = [match for match in found if match]
        return _digest_of(found[0].group(1)) if len(found) == 1 else None

    def release_tags(self, ops, digest: str) -> set[str]:
        """The release tags `package` holds for the digest (none when gcloud fails)."""
        found = self._images(ops, f"--filter=version={digest}", "--format=value(tags)")
        return {t for words in found for t in words if is_release_tag(t)}

    def tag_of(
        self, ops, digest: str | None, deployed: str | None = None
    ) -> tuple[str | None, str | None]:
        """(the one release tag the digest holds, None), or (None, why it is unknown).
        A digest that holds none goes by `deployed`, the digest it was deployed from.
        With `version_url`, `/version` must name that same tag: `dev`, malformed data,
        an error or no answer leaves it unknown."""
        if not (digest and self.package):
            return None, "no image digest, or no package to read its tag from"
        tags = self.release_tags(ops, digest)
        if not tags and deployed and deployed != digest:
            tags = self.release_tags(ops, deployed)
        if len(tags) != 1:
            why = f"the image digest holds {len(tags)} release tags, not one"
            if not tags and not deployed:
                why += ", and the digest it was deployed from isn't known"
            return None, why
        (tag,) = tags
        if self.version_url and _version_tag(ops, self.version_url) != tag:
            return None, f"/version doesn't name {tag}, the image's tag"
        return tag, None

    def digest_of_tag(self, ops, tag: str) -> str | None:
        if not self.package:
            return None
        # gcloud's `tags:` matches part of a tag, so `v2026.12.21` finds `v2026.12.21.2`'s
        # image too: only the images holding exactly this tag count.
        found = self._images(
            ops, f"--filter=tags:{tag}", "--format=value(version,tags)"
        )
        digests = {_digest_of(" ".join(w)) for w in found if tag in w} - {None}
        return digests.pop() if len(digests) == 1 else None

    def revision_ready(self, ops, name: str) -> bool | None:
        revision = self.revision(ops, name)
        return _ready(revision) if isinstance(revision, dict) else None


class VersionEndpoint:
    """A service whose `/version` is all that tells what serves (no revision)."""

    def __init__(self, url: str):
        self.url = url

    def read(self, ops) -> Serving | None:
        tag = _version_tag(ops, self.url)
        return Serving(tag=tag, revision=tag, ready=bool(tag)) if tag else None

    def revision_ready(self, ops, name: str) -> bool | None:
        return None


def _command_json(ops, argv: list[str], timeout: float, empty: str):
    """An operator command's JSON answer (`empty` for no output), or None when it failed
    or answered something else. Its time-out is at most what is left of the budget."""
    result = ops.runner(argv, timeout=ops.time_left(timeout))
    if result.code != 0:
        return None
    try:
        return json.loads(result.stdout or empty)
    except ValueError:
        return None


def _ready(resource: dict, condition: str = "Ready") -> bool:
    """Whether a Cloud Run revision's or service's condition is "True"."""
    conditions = (resource.get("status") or {}).get("conditions") or []
    return any(
        c.get("type") == condition and c.get("status") == "True" for c in conditions
    )


def _digest_of(text: str) -> str | None:
    match = re.search(r"sha256:[0-9a-f]{64}", text or "")
    return match.group(0) if match else None


def _version_tag(ops, url: str) -> str | None:
    try:
        with ops.http.within(READ_BUDGET):
            answer = ops.http.request(
                "GET", url, headers={"Accept": "application/json"}
            )
    except (Unreachable, Outcome):
        return None
    body = answer.json() if answer.status == 200 else None
    version = body.get("version") if isinstance(body, dict) else None
    return version if is_release_tag(version) else None


class GitHubRuns:
    """A deploy workflow's runs through `gh run list`. Its run titles must name the
    environment, `staging` or `production` (slauth's `run-name` does); `exclude` drops
    titles matching a pattern first. A title naming neither, or both, could be either's,
    so a run with one that matters makes the answer uncertain (None: not safe), and so
    does a history holding no run of this environment: something deployed what serves.
    A workflow with no runs at all has none. The list is read `limit` runs deep, every
    environment's together: a full page may leave a run out (one created earlier and
    re-run since), so it is uncertain too."""

    FAILED = ("failure", "cancelled", "timed_out", "startup_failure", "action_required")
    FIELDS = "databaseId,status,conclusion,createdAt,updatedAt,displayTitle"

    def __init__(
        self, workflow: str, *, repo: str, exclude: str | None = None, limit: int = 1000
    ):
        self.workflow = workflow
        self.repo = repo
        self.exclude = re.compile(exclude) if exclude else None
        self.limit = limit

    def _list(self, ops) -> list[dict] | None:
        """Every run listed, or None when unreadable or the page came back full."""
        argv = ["gh", "run", "list", "--workflow", self.workflow, "--repo", self.repo]
        argv += ["--limit", str(self.limit), "--json", self.FIELDS]
        runs = _command_json(ops, argv, 60, "[]")
        if not isinstance(runs, list) or len(runs) >= self.limit:
            return None
        return [run for run in runs if isinstance(run, dict)]

    def _sorted(self, runs: list[dict], env: str) -> tuple[list[dict], list[dict]]:
        """(`env`'s runs, those whose title names no environment, or more than one).
        Excluded titles are in neither, nor is another environment's run."""
        mine, unknown = [], []
        for run in runs:
            title = str(run.get("displayTitle", ""))
            if self.exclude and self.exclude.search(title):
                continue
            named = {
                name
                for name in {env, *ENVIRONMENTS} - {"local"}
                if re.search(rf"(?<![\w-]){re.escape(name)}(?![\w-])", title, re.ASCII)
            }
            if len(named) != 1:
                unknown.append(run)
            elif env in named:
                mine.append(run)
        return mine, unknown

    def failed_since(self, ops, env: str, since: float | None, serving_tag: str | None):
        """The failed or cancelled deploy runs that ended (were last updated) after the
        serving release was deployed, or at a time that can't be read; None when that
        can't be told."""
        listed = self._list(ops)
        if listed is None:
            return None
        runs, unknown = self._sorted(listed, env)
        if listed and not runs:  # what deployed the serving release isn't seen here
            return None
        if since is None and serving_tag:
            # The whole tag: `v2026.12.01` isn't in `v2026.12.01.2`'s title.
            whole = re.compile(rf"(?<![\w.+-]){re.escape(serving_tag)}(?![.+-]?\w)")
            done = [
                _parse_time(r.get("createdAt"))
                for r in runs
                if r.get("conclusion") == "success"
                and whole.search(str(r.get("displayTitle", "")))
            ]
            done = [t for t in done if t is not None]
            since = max(done) if done else None
        if since is None:
            return None

        def after(run):
            ended = _parse_time(run.get("updatedAt"))
            # gh prints a time it doesn't have as year 1.
            return ended is None or ended <= 0 or ended > since

        def failed(found):
            return [r for r in found if r.get("conclusion") in self.FAILED and after(r)]

        return None if failed(unknown) else failed(runs)

    def active(self, ops, env: str):
        """The environment's runs that aren't `completed`: queued, in progress, or held
        (`pending` behind a concurrency group, `waiting`, `requested`), and one with no
        status. None when unknown (one whose title names no environment, or both, may be
        this one's). One listing, so a run can't change status between two."""
        listed = self._list(ops)
        if listed is None:
            return None
        live = [run for run in listed if run.get("status") != "completed"]
        runs, unknown = self._sorted(live, env)
        return None if unknown else runs


@dataclasses.dataclass
class Rollback:
    """How an app rolls back, and when that is safe without a person (3.8).

    `command` is one line with {target}, {env}, {service}, {new_revision}, {new_tag},
    {target_tag}, {target_revision} filled in from the record; `target` names which value
    {target} is ("tag" or "revision"). {env} is the environment's name (`production`),
    {service} its Cloud Run service (`demo-prod`), for an environment served by a CloudRun.
    `migrations` and `blockers` are paths whose change between the serving and the new
    release makes it unsafe. They compare those two releases only: an app
    whose rollback applies files from `main` (a service manifest, the workflow) must compare
    the target with `main` in `conditions` before `rehearsed` is set. `floors` are tags a rollback mustn't
    cross; `rehearsed` maps an environment to the date it was rehearsed (None: never).
    `deploy_runs` reads failed and active deploy runs (GitHubRuns); without it nothing is
    safe. `conditions(ops, record)` returns the app's own reasons (a list) against it."""

    command: str
    target: str = "tag"
    migrations: tuple = ()
    blockers: tuple = ()
    floors: tuple = ()
    undoes_feature: bool = True
    rehearsed: dict = dataclasses.field(default_factory=dict)
    deploy_runs: object = None
    conditions: object = None

    def render(
        self,
        env: str,
        *,
        target_tag=None,
        target_revision=None,
        new_tag=None,
        new_revision=None,
        service=None,
    ) -> str:
        values = {
            "env": env,
            "target_tag": target_tag or "<target tag>",
            "target_revision": target_revision or "<target revision>",
            "new_tag": new_tag or "<new tag>",
            "new_revision": new_revision or "<new revision>",
            **({"service": service} if service else {}),
        }
        values["target"] = (
            values["target_revision"]
            if self.target == "revision"
            else values["target_tag"]
        )
        try:
            return self.command.format(**values)
        except (KeyError, IndexError, ValueError):
            raise KitError(
                "Rollback.command names a placeholder the kit doesn't fill"
            ) from None


def _git(ops, *args) -> CmdResult:
    return ops.runner(["git", *args], cwd=str(ops.root), timeout=ops.time_left(60))


def _commit_of(ops, tag: str) -> str:
    """`tag`'s commit in this checkout, or "" when it doesn't resolve."""
    result = _git(ops, "rev-parse", "--verify", "--quiet", f"{tag}^{{commit}}")
    return result.stdout.strip() if result.code == 0 else ""


def git_log(ops, serving: str | None, new: str) -> list[str] | None:
    if not serving:
        return None
    result = _git(ops, "log", "--oneline", "--no-decorate", f"{serving}..{new}")
    if result.code != 0:
        return None
    return [_URL.sub("[url]", line) for line in result.stdout.splitlines()]


_RUN_NAME_FIX = "the workflow's `run-name` must name the environment"


def safe_alone(
    ops,
    rollback: Rollback | None,
    env: str,
    *,
    serving: Serving | None,
    new_tag: str,
    new_revision: str | None = None,
    part: str | None = None,
    record: dict | None = None,
) -> tuple[bool, list[str]]:
    """3.8's "Safe alone", computed: every reason it isn't. Uncertain is not safe."""
    reasons: list[str] = []
    if rollback is None or not rollback.command:
        return False, ["no rollback command is declared"]
    if not (rollback.rehearsed or {}).get(env):
        reasons.append(f"the rollback was never rehearsed in {env}")
    if part == "feature" and not rollback.undoes_feature:
        reasons.append("the rollback doesn't undo the feature path")
    serving_tag = serving.tag if serving else None
    if serving is None or not serving_tag:
        reasons.append("what serves (the rollback target) couldn't be read")
    elif rollback.target == "revision" and not serving.revision:
        reasons.append("the serving revision couldn't be read")
    if serving is not None and serving_tag and not serving.digest:
        reasons.append(
            "the rollback target has no image digest (read from /version alone), so the "
            "image a rollback would serve isn't pinned"
        )
    if (
        serving is not None
        and rollback.target == "revision"
        and serving.deployed_digest not in (None, serving.digest)
    ):
        reasons.append(
            "the rollback target runs a manifest of an image index: once traffic moves "
            "back to it, the smoke couldn't tell which release it serves"
        )
    if serving_tag and serving_tag == new_tag:
        reasons.append(
            "the new tag is the serving tag: a redeploy is never rolled back alone"
        )
    if serving and new_revision and serving.revision == new_revision:
        reasons.append("the rollback target is the new revision")
    commits = {}
    for name, tag in (("serving", serving_tag), ("new", new_tag)):
        if not tag:
            continue
        commit = _commit_of(ops, tag)
        if commit:
            commits[name] = commit
        else:
            reasons.append(
                f"the {name} tag {tag} doesn't resolve to a commit in this checkout"
            )
    if len(commits) == 2:
        ancestry = _git(
            ops, "merge-base", "--is-ancestor", commits["serving"], commits["new"]
        )
        if ancestry.code == 1:
            reasons.append(
                f"the history isn't linear: {serving_tag} isn't an ancestor of {new_tag}"
            )
        elif ancestry.code != 0:
            reasons.append("git couldn't tell the ancestry")
        for label, paths in (
            ("migration", rollback.migrations),
            ("blocker path", rollback.blockers),
        ):
            for path in paths:
                changed = _git(
                    ops,
                    "diff",
                    "--name-only",
                    commits["serving"],
                    commits["new"],
                    "--",
                    path,
                )
                if changed.code != 0:
                    reasons.append(f"git couldn't diff {path}")
                elif changed.stdout.strip():
                    count = len(changed.stdout.split())
                    reasons.append(f"a {label} changed: {count} file(s) under {path}")
    serving_order, new_order = parse_tag(serving_tag), parse_tag(new_tag)
    for floor in rollback.floors:
        floor_order = parse_tag(floor)
        if floor_order is None or serving_order is None or new_order is None:
            reasons.append(f"the floor {floor} can't be compared")
        elif serving_order < floor_order <= new_order:
            reasons.append(
                f"the floor {floor} lies between {serving_tag} and {new_tag}"
            )
    if rollback.deploy_runs is None:
        reasons.append(
            "no deploy run reader is declared, so a failed deploy can't be ruled out"
        )
    else:
        failed = rollback.deploy_runs.failed_since(
            ops, env, serving.deployed_at if serving else None, serving_tag
        )
        if failed is None:
            reasons.append(
                "the deploy runs since the serving release couldn't be read or told apart "
                f"({_RUN_NAME_FIX})"
            )
        elif failed:
            reasons.append(
                f"{len(failed)} deploy run(s) failed or were cancelled since the serving release"
            )
    if serving is not None and serving.ready is not True:
        reasons.append("the rollback target isn't known to be ready")
    if rollback.conditions is not None and record is not None:
        reasons.extend(str(r) for r in rollback.conditions(ops, record) or ())
    return not reasons, reasons


# --- the declaration ------------------------------------------------------------------


@dataclasses.dataclass
class Env:
    """One environment: the app's public base `url`, slauth's `issuer`, any more origins
    the app answers on (`hosts`), credential-less `storage_hosts`, how to read what serves
    (`serving`: CloudRun, VersionEndpoint, or None), and slauth's session cookie name."""

    url: str
    issuer: str
    hosts: tuple = ()
    storage_hosts: tuple = ()
    serving: object = None
    cookie: str = "__Host-slauth_session"


@dataclasses.dataclass(eq=False)
class Feature:
    """The billable `feature` tier (3.14): one real scenario of the app's core job.

    `budget` (seconds, at most 30 minutes) includes cleanup: the scenario stops waiting
    with `cleanup_reserve` seconds left (two minutes; at least 30 s, for an app whose
    cleanup is short, so that a short scenario can have a short budget). `cost` is the declared cost per run, `poll` the most polls,
    `storage_hosts` where credential-less fetches of returned URLs may go. The app
    supplies `scenario(run, fx)` (it creates its objects, journals each id with
    `fx.journal`, calls `fx.submitting()` immediately before the billable call and
    `fx.submitted(<the app's run id>)` as soon as it answers, waits with `fx.poll`,
    verifies, and returns the main line's detail), and optionally `precheck(run, fx)`
    (before anything is created or spent), `cleanup(run, fx)` (always runs, inside the
    budget, after an error too) and `reconcile(run, fx, state)` (for a `submitting` or
    `submitted` state left by an earlier run, found again by `state["name"]`, its
    `smoke-<run id>`: PASS, FAIL or NOTRUN for the job it found, ABSENT when it is sure
    no job has that name, else None). The kit records a scenario over only when it
    answered `submitted` with the app's run id and then saw the job end or had its
    cleanup confirmed, or when `reconcile` ends it (after running `cleanup` with the
    recorded scenario's `fx`). A cleanup that failed after its scenario ended is run again
    by the next run of that deploy without --no-feature, bound to the recorded `fx`, for an
    app that declares `reconcile` (its cleanup works from the record; another's may not);
    the recorded outcome never becomes a PASS. A scenario of another smoke user is neither
    reconciled nor cleaned up. A forced scenario with no deployment record keeps its state in
    a record of its own, where no later run cleans up again."""

    budget: float
    cost: str
    poll: int
    storage_hosts: tuple = ()
    _: dataclasses.KW_ONLY
    scenario: object
    name: str = "scenario"
    describe: str = ""
    interval: float = 15.0
    precheck: object = None
    cleanup: object = None
    reconcile: object = None
    impact: str | None = None
    cleanup_reserve: float = FEATURE_CLEANUP_RESERVE

    def __post_init__(self):
        if not 0 < self.budget <= FEATURE_MAX_BUDGET:
            raise KitError("a feature's budget is at most 30 minutes, cleanup included")
        self.cleanup_reserve = float(self.cleanup_reserve)
        if not self.cleanup_reserve >= CLEANUP_BUDGET:  # NaN too
            raise KitError(
                f"a feature's cleanup_reserve is at least {CLEANUP_BUDGET:g} seconds"
            )
        if self.budget <= self.cleanup_reserve:
            raise KitError(
                f"a feature's budget must leave its {self.reserve_text} of cleanup"
            )
        self.budget, self.poll = float(self.budget), int(self.poll)
        self.interval, self.storage_hosts = (
            float(self.interval),
            tuple(self.storage_hosts),
        )

    @property
    def id(self) -> str:
        return f"feature.{self.name}"

    @property
    def reserve_text(self) -> str:
        """`cleanup_reserve` in words."""
        if self.cleanup_reserve == FEATURE_CLEANUP_RESERVE:
            return "two minutes"
        return f"{self.cleanup_reserve:g} seconds"


@dataclasses.dataclass
class Check:
    id: str
    tier: str
    fn: object
    since: str | None = None
    profiles: tuple | None = None
    required: bool = True
    impact: str | None = None


@dataclasses.dataclass
class Result:
    id: str
    tier: str
    required: bool
    status: str
    detail: str = ""
    impact: str | None = None
    duration_ms: int = 0
    part: str = "fast"
    code: str | None = None


@dataclasses.dataclass(eq=False)
class App:
    """An app's smoke: its environments, checks, credential fields, feature and rollback.

    `fields` maps a tier to the credential fields it needs (`"mfa.totp_secret"` for a
    sub-table); `email` and `password` are always needed once anything signs in. A missing
    field is exit 2. `under_test=True` is slauth's own smoke (slauth's trouble is then a
    FAIL, and --url moves the issuer with the base). `adopted` is the app's first release
    carrying the kit: an older --tag runs only the minimum (health, anon, signin, and build
    checks with no `since`), never the feature; the kit's own sign-in stays when that drops
    every check that signs in. `setup(run)` is the app's onboarding for --setup. `impact` overrides the
    default IMPACT per tier. `routes` are the app's route templates (`/api/items/{id}`):
    a path is printed only as one of these or slauth's, any other as `/…`. `secret_fields`
    names the credential fields to keep out of every output beside the kit's own
    (`SECRET_FIELDS`, and any name holding `secret`), in a sub-table too. `epilog` ends
    --help, printed as written (the app's environment variables, say)."""

    name: str
    envs: dict
    _: dataclasses.KW_ONLY
    under_test: bool = False
    adopted: str | None = None
    fields: dict | None = None
    credentials: CredentialSource | None = None
    feature: Feature | None = None
    rollback: Rollback | None = None
    impact: dict | None = None
    setup: object = None
    fast_budget: float | None = None
    routes: tuple = ()
    secret_fields: tuple = ()
    epilog: str | None = None
    checks: list[Check] = dataclasses.field(default_factory=list, init=False)

    def __post_init__(self):
        if not re.fullmatch(r"[a-z0-9][a-z0-9-]*", self.name):
            raise KitError("an app name is lowercase letters, digits and dashes")
        for env, value in self.envs.items():
            if env not in ENVIRONMENTS or not isinstance(value, Env):
                raise KitError("envs maps local, staging or production to an Env")
        if self.adopted is not None and not is_release_tag(self.adopted):
            raise KitError("adopted is a release tag")
        if isinstance(self.secret_fields, str):  # its letters would name nothing
            raise KitError("secret_fields is a tuple of field names")
        self.fields = {tier: tuple(v) for tier, v in (self.fields or {}).items()}
        self.impact = dict(self.impact or {})
        if self.feature is not None and self.feature.impact:
            self.impact.setdefault("feature", self.feature.impact)
        self.fast_budget = self.fast_budget or (
            SLAUTH_FAST_BUDGET if self.under_test else FAST_BUDGET
        )

    def check(
        self,
        id: str,
        tier: str,
        since: str | None = None,
        profiles=None,
        *,
        required=None,
        impact=None,
    ):
        """Declare a check: `<tier>.<name>`, in declaration order within its tier. `since`
        is the first release it applies to; `profiles` the environments it runs in."""
        if tier not in TIERS or tier == "feature":
            raise KitError(
                f"{tier} isn't a tier a check can declare (the feature is a Feature)"
            )
        if not re.fullmatch(rf"{tier}\.[a-z0-9][a-z0-9.-]*", id):
            raise KitError(f"a check id is <tier>.<name>: {id}")
        if any(c.id == id for c in self.checks) or id in KIT_CHECKS:
            raise KitError(f"the check id {id} is taken")
        if since is not None and not is_release_tag(since):
            raise KitError(f"since is a release tag: {id}")
        if required is None:
            required = tier not in REPORT_ONLY_TIERS

        def declare(fn):
            self.checks.append(
                Check(
                    id,
                    tier,
                    fn,
                    since,
                    tuple(profiles) if profiles else None,
                    required,
                    impact,
                )
            )
            return fn

        return declare

    def impact_for(self, tier: str, override: str | None = None) -> str:
        text = override or self.impact.get(tier) or DEFAULT_IMPACT.get(tier, "")
        return text.replace("{app}", self.name)

    def main(self, argv=None):
        raise SystemExit(self.run_cli(argv))

    def run_cli(
        self,
        argv=None,
        *,
        root=None,
        runner=None,
        clock=None,
        stdin=None,
        stdout=None,
        stderr=None,
        environ=None,
    ) -> int:
        out = stdout or sys.stdout
        err = stderr or sys.stderr
        redactor = Redactor()
        try:
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                args = _parser(self).parse_args(argv)
        except (
            SystemExit
        ) as stop:  # argparse's own exits (usage, --help) keep their code
            return stop.code if isinstance(stop.code, int) else EXIT_CANT_START
        try:
            if TESTING and (not root or runner is None):
                raise KitError(
                    "a test passes root= and runner= (this process imported slsmoke_fakes), "
                    "so that nothing touches the real checkout"
                )
            session = Run(
                self,
                args,
                root=root,
                runner=runner or run_command,
                clock=clock or Clock(),
                stdin=stdin if stdin is not None else sys.stdin,
                out=out,
                err=err,
                redactor=redactor,
                environ=environ if environ is not None else os.environ,
            )
            return session.execute()
        except BaseException as error:  # noqa: BLE001 - any uncaught error (a SystemExit from a check too) is exit 2, and shows no text
            print(_error_line(error, redactor), file=err, flush=True)
            return EXIT_CANT_START


def _error_line(error: BaseException, redactor) -> str:
    """exit 2's lines: a KitError's own text, redacted, each of its lines by itself (a line
    is cut at 300 characters); any other error shows none."""
    if isinstance(error, KeyboardInterrupt):
        return "ERROR   interrupted (KeyboardInterrupt); exit 2 (nothing is a verdict)"
    if isinstance(error, KitError):
        lines = str(error).splitlines() or [""]
        return "\n".join(redactor(f"ERROR   {line}") for line in lines)
    frames = traceback.extract_tb(error.__traceback__)
    where = (
        f" at {Path(frames[-1].filename).name}:{frames[-1].lineno} in {frames[-1].name}"
        if frames
        else ""
    )
    return f"ERROR   an uncaught {type(error).__name__}{where}; exit 2 (nothing is a verdict)"


_SWITCHES = {
    "--no-feature": "skip the feature tier; the recorded outcome carries",
    "--feature": "force a new feature scenario (locally: run it at all)",
    "--credential-stdin": "the credential as JSON on stdin",
    "--setup": "make the smoke user ready in this app, then exit",
    "--record": "write the deployment record for --tag, then exit",
    "--report-only": "with --record: a failure arms no clock",
    "--deployed": "add the new revision to the record, then exit",
    "--feature-reconciled": "a person reconciled a submitted feature",
    "--abandon": "the recorded deploy never served: release its lock",
    "--superseded": "the recorded deploy served and was replaced before --deployed: close its record",
}
_OPTIONS = {  # "--flag [METAVAR]": help
    "--tag": "the release tag (required for staging and production)",
    "--only": "tiers or check ids, comma-separated: a partial run, never a pass",
    "--skip": "tiers or check ids, comma-separated: a partial run, never a pass",
    "--url": "the app's base, for local only",
    "--json": f"where the summary goes (default ~/{STATE_HOME}/<app>/<env>-<tag>.json)",
    "--workflow-run": "with --deployed: the deploy's workflow run id",
    "--attempt": "with --deployed: the workflow run's attempt",
    "--drill-fail CHECK_ID": "staging only: that check reports a synthetic FAIL",
    "--confirm RUN_ID": "confirm a failed production run (its NEXT lines say how)",
    "--session": "the session token an incident is opened with",
    "--expect-revision NAME": "with --deployed, --superseded or a smoke run: the revision this deploy made",
    "--record-id ID": "with --deployed, --abandon, --superseded or a smoke run: the deployment record it is for",
    "--scenario NAME": "with --feature-reconciled: the scenario a person reconciled, as its NEXT line names it",
}


def _parser(app: App) -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="smoke.py",
        description=f"The post-deploy smoke for {app.name} (slsmoke kit {KIT_VERSION}).",
        epilog=app.epilog,
        formatter_class=argparse.RawDescriptionHelpFormatter
        if app.epilog
        else argparse.HelpFormatter,
    )
    parser.add_argument("environment", choices=sorted(app.envs))
    for flag, text in _SWITCHES.items():
        parser.add_argument(flag, action="store_true", help=text)
    for flag, text in _OPTIONS.items():
        name, _, metavar = flag.partition(" ")
        parser.add_argument(name, metavar=metavar or None, help=text)
    parser.add_argument(
        "--incident",
        nargs=2,
        metavar=("ID", "EVENT"),
        help="show|discussing|wake|rolling-back|rolled-back|stopped",
    )
    return parser


# --- the feature harness ----------------------------------------------------------------


class FeatureContext:
    """What a feature scenario gets beside `run` (named `fx`)."""

    def __init__(self, run: Run, feature: Feature):
        self.run = run
        self.feature = feature
        self.name = f"smoke-{run.run_id}"
        self.started = run.clock.now()
        self.deadline = self.started + feature.budget
        self.wait_until = self.deadline - feature.cleanup_reserve
        self.polls = 0
        self.app_run_id: str | None = None
        self.sending = False
        self.lost_mark = 0
        self.terminal = False
        self.measured_cost: str | None = None
        self.uncertain: str | None = None
        self.ids: list[dict] = []
        self.reported = False

    def journal(self, kind: str, ident, name: str | None = None) -> None:
        """Record an id the moment it is returned, so a lost process leaves it for the
        next run's sweep."""
        clean = functools.partial(self.run.redactor, limit=None)
        entry = {
            "kind": clean(kind),
            "id": clean(ident),
            "name": clean(name or self.name),
        }
        self.ids.append(entry)
        self.run._feature_state(journal=list(self.ids))

    def submitting(self) -> None:
        """Call immediately before the billable call: the state `submitting` is written
        first, so a crash or a lost answer leaves it, and no later run starts another
        scenario until the app's `reconcile` finds this one by its name (`smoke-<run id>`)
        or a person runs --feature-reconciled --scenario <its name>."""
        if not self.run._still_serves():  # raised before anything is spent or recorded
            raise NotRun(
                "not submitted: the expected revision isn't known to serve any more",
                code="superseded" if self.run.superseded_by else "operator",
            )
        self.sending, self.lost_mark = True, self.run.http.lost
        self.run._feature_state(state="submitting")

    def submitted(self, app_run_id) -> None:
        """The billable call answered: record `submitted` and the app's run id first."""
        self.sending, self.app_run_id = True, str(app_run_id)
        self.run._feature_state(state="submitted", app_run_id=self.app_run_id)

    def info(self, text: str) -> None:
        self.run._emit("INFO", self.feature.id, text)

    def pass_(self, name: str, detail: str = "") -> None:
        """A line of its own, `feature.<name>`, that passed."""
        self.run._result(f"feature.{name}", PASS, detail, part="feature")

    @contextlib.contextmanager
    def step(self, name: str):
        """A named step: `with fx.step("episode") as step: ...; step.detail = "..."`. It
        reports `feature.<name>`: PASS when the block ends, or what it raised (then the
        scenario stops)."""
        step = Step()
        started = self.run.clock.now()
        try:
            yield step
        except (Outcome, Unreachable) as error:
            outcome = self.run._as_outcome(error)
            self.run._result(
                f"feature.{name}",
                outcome.status,
                outcome.detail,
                part="feature",
                code=outcome.code,
                started=started,
            )
            self.reported = True
            raise outcome from None
        self.run._result(
            f"feature.{name}", PASS, step.detail, part="feature", started=started
        )

    def warn(self, name: str, detail: str) -> None:
        self.run._result(
            f"feature.{name}", WARN, detail, part="feature", required=False
        )

    # fail, upstream and unclassified report the job's terminal outcome (it ended).

    def fail(self, detail: str):
        self.terminal = True
        raise Failed(detail)

    def upstream(self, detail: str):
        """A cause positively identified as outside the app: NOTRUN feature.upstream."""
        self.terminal = True
        raise NotRun(detail, code="feature.upstream")

    def unclassified(self, detail: str):
        """A failure whose cause can't be told: NOTRUN feature.unclassified."""
        self.terminal = True
        raise NotRun(detail, code="feature.unclassified")

    def cancel_uncertain(self, detail: str) -> None:
        """A run may still be in flight after cleanup (a 204 doesn't prove it stopped):
        `cleanup.incomplete`, and the state stays `submitted` until a person reconciles it."""
        self.uncertain = detail

    def measured(self, cost: str) -> None:
        self.measured_cost = cost
        self.info(f"measured cost {cost}")

    def poll(self, step, *, interval: float | None = None):
        """Call `step()` until it returns something other than None (the job ended: a
        terminal result was seen), sleeping `interval` between calls, refreshing the run's
        tokens when less than two minutes remain. Stops (NOTRUN, budget) at the declared
        poll count or with the feature's `cleanup_reserve` (two minutes) left."""
        interval = self.feature.interval if interval is None else interval
        while True:
            if self.polls >= self.feature.poll:
                raise NotRun(
                    f"stopped after {self.polls} polls, the declared count",
                    code="budget",
                )
            if self.run.clock.now() >= self.wait_until:
                raise NotRun(
                    f"stopped waiting with {self.feature.reserve_text} left for cleanup",
                    code="budget",
                )
            self.polls += 1
            self.run.keep_tokens_alive()
            value = step()
            if value is not None:
                self.terminal = True
                return value
            self.run.clock.sleep(
                min(interval, max(0.0, self.wait_until - self.run.clock.now()))
            )

    def retry_busy(
        self, send, *, tries: int = BUSY_TRIES, delay: float = BUSY_DELAY
    ) -> Response:
        """A delete that answers 503 (busy) is tried again, up to `tries` times, `delay`
        seconds apart. Returns the last answer."""
        answer = send()
        for _ in range(tries - 1):
            if answer.status != 503:
                return answer
            self.info(f"busy (503); trying again in {int(delay)}s")
            self.run.clock.sleep(delay)
            answer = send()
        return answer


class Step:
    detail = ""


# --- one run ------------------------------------------------------------------------------


class Run:
    """The context a check gets, and the runner of one invocation."""

    def __init__(
        self, app: App, args, *, root, runner, clock, stdin, out, err, redactor, environ
    ):
        self.app = app
        self.args = args
        self.runner = runner
        self.clock = clock
        self.stdin = stdin
        self.out = out
        self.err = err
        self.redactor = redactor
        self.environ = environ
        self.env_name = args.environment
        self.env: Env = app.envs[self.env_name]
        self.tag = args.tag
        self.run_id = secrets.token_hex(3)
        self.started = clock.now()
        self.started_wall = clock.time()
        self.root = Path(root).resolve() if root else _checkout_root(runner)
        self.main_checkout = _main_checkout(runner, self.root)
        smoke = self.main_checkout / ".smoke"
        self.state_dir = (
            StateDir(smoke) if root else StateDir(_state_home(app.name), legacy=smoke)
        )
        if not root:  # printed for a person to open (`StateDir.show`)
            redactor.public_paths.add(str(self.state_dir.path))
        self.url = (args.url or self.env.url).rstrip("/")
        # slauth's own smoke runs against the issuer itself, so its --url moves both.
        moved = args.url if app.under_test else None
        self.issuer = (moved or self.env.issuer).rstrip("/")
        self.issuer_origin = origin_of(self.issuer)
        storage = [
            *self.env.storage_hosts,
            *(app.feature.storage_hosts if app.feature else ()),
        ]
        self.http = Http(
            allow=[self.url, self.issuer, *self.env.hosts],
            storage=storage,
            user_agent=f"slsmoke/{KIT_VERSION} ({app.name}; {self.env_name})",
            clock=clock,
            redactor=redactor,
            local_hosts=_local_hosts(app) if self.env_name == "local" else (),
        )
        self.http.start_phase(None, reserve=CLEANUP_REQUESTS)
        redactor.declare_public(self.url, self.issuer, *self.env.hosts)
        redactor.declare_public_path(self.main_checkout, self.root)
        redactor.declare_routes(*KIT_APP_ROUTES, *app.routes)
        self.state: dict = {}
        self.results: list[Result] = []
        self.credential: dict = {}
        self.source: CredentialSource | None = None
        self.slauth: Slauth | None = None
        self.others: dict[str, Slauth] = {}  # `slauth_for`'s, kept for cleanup
        self.refused_users: set = set()
        self._status: tuple | None = None
        self._current: Check | None = None
        self._cleanups: list = []
        self.partial = False
        self._only: set = set()
        self._skip: set = set()
        self._skipped: list[Check] = []
        self._too_old: list[tuple[Check, str]] = []
        self.fast_verdict: str | None = None
        self.record_path: Path | None = None
        self.record: dict | None = None
        self.forced_path: Path | None = None  # a forced scenario's own record
        self.feature_verdict: str | None = None
        self.feature_state: dict | None = None
        self.measured_cost: str | None = None
        self.uncaught: BaseException | None = None
        self.interrupted: BaseException | None = None  # the Ctrl-C a feature stopped on
        self.opened: dict | None = None  # the incident this run opened
        self._fx: FeatureContext | None = None
        self.expected_revision: str | None = None  # --expect-revision
        self.superseded_by: str | None = None  # the other revision seen serving since
        self.generation: int | None = None  # the service's, when the run started
        self.service_changed = False
        # A later read of what serves failed, or found the service changed: no PASS counts.
        self.revision_unread = False
        self.unattributed = (
            False  # a feature outcome was saved without knowing what serves
        )

    # The API a check uses.

    def _set(self, status: str, detail: str) -> None:
        self._status = (status, detail)

    def pass_(self, detail: str = "") -> None:
        self._set(PASS, detail)

    def warn(self, detail: str = "") -> None:
        self._set(WARN, detail)

    def fail(self, detail: str):
        raise Failed(detail)

    def notrun(self, detail: str, code: str | None = None):
        raise NotRun(detail, code)

    def info(self, text: str) -> None:
        self._emit("INFO", self._current.id if self._current else "run", text)

    def get(self, key: str):
        """A value an earlier check stored in `run.state`; NOTRUN when it isn't there."""
        if key not in self.state:
            raise NotRun(f"needs {key}, which an earlier check didn't produce")
        return self.state[key]

    def secret(self, value) -> None:
        """Keep a value out of every output."""
        self.redactor.secret(value)

    def bind(self, value: str, *origins) -> Secret:
        """A credential the app returned, bound to the app's origins (or those given)."""
        self.redactor.secret(value)
        return Secret(value, origins or [self.url, *self.env.hosts])

    @property
    def pat(self) -> Secret:
        value = self.credential.get("pat")
        if not value:
            raise KitError("the credential has no pat")
        return Secret(value, [self.issuer, self.url, *self.env.hosts])

    def on_cleanup(self, check_id: str, fn) -> None:
        """Run `fn()` in the cleanup phase, while still signed in (last registered first)."""
        self._cleanups.append((check_id, fn))

    def call(
        self,
        method: str,
        path: str,
        *,
        bearer=None,
        json=None,
        form=None,
        headers=None,
        storage=False,
        body=None,
        origin=True,
        timeout: float | None = None,
    ):
        """A request to the app (a path on its base, or a full allowlisted URL). Unsafe
        requests carry the app's public Origin (`origin=False` leaves it off, as an MCP
        client does). No answer is the service failing (FAIL), or slauth's (NOTRUN) in an
        app's smoke, or with `storage=True` the storage host's (NOTRUN, storage).
        `timeout` is the seconds to wait for this answer in place of 30, for a synchronous
        call known to be slow; the current budget still ends it."""
        url = path if path.startswith(("http://", "https://")) else self.url + path
        headers = dict(headers or {})
        unsafe = method.upper() in _UNSAFE
        if origin and unsafe and not storage and origin_of(url) != self.issuer_origin:
            headers.setdefault("Origin", origin_of(self.url))
        write = self.args.setup and unsafe
        if write:
            self.time_left(CLEANUP_BUDGET)  # past the budget: nothing is sent
        try:
            # --setup's end never cuts a write short: the app may be minting a token.
            with (
                self.http.within(CLEANUP_BUDGET, extend=True)
                if write
                else contextlib.nullcontext()
            ):
                return self.http.request(
                    method.upper(),
                    url,
                    headers=headers,
                    json_body=json,
                    form=form,
                    body=body,
                    bearer=bearer,
                    storage=storage,
                    timeout=timeout,
                )
        except Unreachable as error:
            outcome = self._as_outcome(error)
            if outcome.status == FAIL and self._is_storage(error.origin):
                outcome = _storage_fault(f"{host_of(error.origin)}: {error.kind}")
            raise outcome from None

    def _is_storage(self, url: str) -> bool:
        """A declared storage host's, and not one of the app's own origins as well (its
        failure is then the app's)."""
        origin = origin_of(url)
        return origin in self.http.storage and origin not in self.http.allow

    def expect(self, answer: Response, *statuses, what: str) -> Response:
        """The answer, if its status is one of `statuses`. Otherwise by the decision table:
        a 429 is NOTRUN with its Retry-After; slauth's 5xx in an app's smoke is NOTRUN, as
        is a storage host's; anything else FAIL. `what` is a route template (`GET /users/me`)."""
        if answer.status in statuses:
            return answer
        if answer.status == 429:
            raise _limited(answer, what)
        if (
            answer.status >= 500
            and origin_of(answer.url) == self.issuer_origin
            and not self.app.under_test
        ):
            raise NotRun(f"blocked by slauth: {what}: {answer.status}", code="slauth")
        if answer.status >= 500 and self._is_storage(answer.url):
            raise _storage_fault(f"{what}: {answer.status}")
        raise Failed(f"{what}: {answer.status}")

    def mcp(self, url: str, token: Secret) -> Mcp:
        return Mcp(self, url, token)

    def pat_refused(self, what: str):
        """The app refused the PAT: FAIL if slauth's validation still accepts it, else
        NOTRUN ("PAT not usable").

        A known gap: it asks `/api/v1/pat/validate`, which accepts a live PAT whoever holds
        it, so when the smoke user has lost its grant for this app the refusal reads as the
        app's FAIL. Introspection would tell, but answers only a resource server with a key.
        Plan 035 removes that route. Before then this needs the app's resource server key in
        smoke-users.toml, a signer for its assertion in the kit, and a decided answer for an
        app that has no key."""
        try:
            valid = self.slauth.pat_valid(self.pat)
        except Outcome:
            raise NotRun(
                f"{what}: the PAT was refused, and slauth couldn't say whether it's valid"
            ) from None
        if valid:
            raise Failed(f"{what}: the app refused a PAT slauth accepts")
        raise NotRun(
            f"PAT not usable: {what} refused it, and so does slauth", code="pat"
        )

    def keep_tokens_alive(self) -> None:
        if self.slauth is None:
            return
        for tokens in _live(self.slauth):
            if tokens.checked:
                self.slauth.keep_alive(tokens)

    def command(
        self, argv, *, timeout: float = 120.0, what: str | None = None
    ) -> CmdResult:
        """An operator-side command (gcloud): missing or failing is NOTRUN, never FAIL.
        Its time-out is at most what is left of the current budget."""
        result = self.runner(list(argv), timeout=self.time_left(timeout))
        name = what or argv[0]
        if result.code == 127:
            raise NotRun(
                f"{name} isn't installed here (operator side)", code="operator"
            )
        if result.code != 0:
            raise NotRun(
                f"{name} failed (exit {result.code}): signed out? (operator side)",
                code="operator",
            )
        return result

    def time_left(self, wanted: float) -> float:
        """`wanted` seconds, or what is left of the current budget if less; NOTRUN
        (budget) when nothing is left."""
        return self.http.time_left(wanted)

    def save_credential(
        self,
        fields: dict,
        *,
        revoke=None,
        grant: str | None = None,
        table=None,
        where: str | None = None,
    ) -> None:
        """--setup's write-back. A token that can't be written, for any reason, is revoked
        (`revoke()`, with time of its own when the setup's ran out), then exit 2 (an
        interrupt is raised again after it). Revoking is an attempt: if it fails too, the
        line names `grant` (the token's name or id, never its value, as in `the PAT smoke
        (id 42)`) for a person to revoke before running --setup again, on `where`: slauth's
        /tokens page, unless the app names its own (`parcel's /settings/tokens page`, a
        path printed only when it is one of App.routes). That instruction comes first in the
        line and the write's error last: a line is cut at 300 characters."""
        try:
            self._register_secrets({table: fields} if table else fields)
            self.source.update(self.env_name, fields, table)
        except BaseException as error:
            revoked = False
            if revoke is not None:
                try:
                    with self.http.within(CLEANUP_BUDGET, extend=True):
                        revoke()
                    revoked = True
                except BaseException:  # noqa: BLE001 - reported below, never raised
                    revoked = False
            why = str(error) if isinstance(error, KitError) else type(error).__name__
            line = (
                f"couldn't write {', '.join(sorted(fields))} to the credentials ({why})"
            )
            if revoked:
                line += "; the token just minted was revoked"
            elif revoke is None and grant is None and where is None:
                line += "; no revocation is declared, so nothing was revoked"
            else:
                by_hand = (
                    ("the revocation failed too: " if revoke else "")
                    + f"REVOKE {grant or 'the token just minted'} by hand on "
                    + (where or f"slauth's /tokens page ({self.issuer})")
                    + ", then run --setup again"
                )
                line = f"{by_hand}; {line}"
            if not isinstance(error, Exception):
                print(self.redactor(f"ERROR   {line}"), file=self.err, flush=True)
                raise
            raise KitError(line) from None
        if table:  # the sub-table, as load() gives it: `mfa` is a nested mapping
            nested = self.credential.get(table)
            self.credential[table] = {
                **(nested if isinstance(nested, dict) else {}),
                **fields,
            }
        else:
            self.credential.update(fields)

    # Ready-made checks an app's smoke calls.

    def check_version(self, path: str = "/version", *, base: str | None = None) -> dict:
        """`build.version`: GET /version. Deployed: `version` equals --tag. Local: the
        running build's `commit` is --tag's commit (when --tag is given)."""
        answer = self.expect(
            self.call("GET", (base or "") + path), 200, what=f"GET {path}"
        )
        body = answer.obj(f"GET {path}")
        version, commit = body.get("version"), body.get("commit")
        if self.env_name == "local":
            if self.tag:
                wanted = _commit_of(self, self.tag)
                if not wanted:
                    raise KitError(
                        f"--tag {self.tag} doesn't resolve to a commit in this checkout"
                    )
                if (
                    not isinstance(commit, str)
                    or len(commit) < 7
                    or not wanted.startswith(commit.lower())
                ):
                    raise Failed(
                        f"the running build's commit isn't {self.tag}'s ({wanted[:12]})"
                    )
            self.pass_(f"{_safe_word(version)}, commit {_safe_word(str(commit)[:12])}")
        else:
            if version != self.tag:
                raise Failed(f"serving {_safe_word(version)}, not {self.tag}")
            self.pass_(f"{self.tag}")
        return body

    def _cloud_run(self) -> CloudRun:
        serving = self.env.serving
        if not isinstance(serving, CloudRun):
            raise NotRun("no Cloud Run service is declared for this environment")
        return serving

    def check_digest(self) -> None:
        """`build.digest`: on Cloud Run, one revision holds all traffic, and its image, or
        the image index it was deployed from, is --tag's digest. gcloud missing or signed
        out, or an image nothing links to a release: NOTRUN. FAIL only for a known other
        image, since a FAIL can start a rollback."""
        serving = self._cloud_run()
        self.command(["gcloud", "--version"], what="gcloud")
        now = serving.read(self)
        if now is None:
            raise NotRun(
                "gcloud couldn't read the service (operator side)", code="operator"
            )
        if not now.revision:
            raise Failed("no single revision holds all traffic")
        wanted = serving.digest_of_tag(self, self.tag) if self.tag else None
        if not wanted:
            raise NotRun(
                f"the digest of {self.tag} couldn't be read (operator side)",
                code="operator",
            )
        if wanted not in (now.digest, now.deployed_digest):
            if now.deployed_digest or (
                now.digest and serving.release_tags(self, now.digest)
            ):
                raise Failed(f"{now.revision} serves another image than {self.tag}")
            raise NotRun(
                f"the image {now.revision} serves couldn't be matched to a release: it "
                "holds no release tag, and the digest it was deployed from isn't known "
                "(operator side)",
                code="operator",
            )
        self.state["serving_revision"] = now.revision
        self.pass_(f"{now.revision} holds all traffic, image {self.tag}")

    def check_health(
        self,
        path: str = "/health",
        *,
        ok=("ok", "healthy"),
        deps_key: str | None = None,
        base: str | None = None,
    ) -> dict:
        """`health.status`: the health route, body read. `status` must be one of `ok`, and
        each dependency under `deps_key` must be too: a 200 with `degraded` fails. `base`
        is another origin of the app's to ask (a backend's own port), as check_version's."""
        answer = self.expect(
            self.call("GET", (base or "") + path), 200, what=f"GET {path}"
        )
        body = answer.obj(f"GET {path}")
        if body.get("status") not in ok:
            raise Failed(f"GET {path}: status {_safe_word(body.get('status'))}")
        names = []
        if deps_key:
            deps = body.get(deps_key)
            if not isinstance(deps, dict):
                raise Failed(f"GET {path}: no {deps_key}")
            for name, value in deps.items():
                state = value.get("status") if isinstance(value, dict) else value
                if state not in ok:
                    raise Failed(
                        f"GET {path}: {_safe_word(name)} is {_safe_word(state)}"
                    )
                names.append(_safe_word(name))
        self.pass_(
            f"{body.get('status')}" + (f" ({', '.join(names)})" if names else "")
        )
        return body

    def check_error_logs(self, *, freshness: str | None = None) -> None:
        """`logs.errors`: ERROR lines on the serving revision since this deploy was recorded,
        or in the last two hours when no record matches; `freshness` (`30m`) asks for that
        window instead. Counts and log names only; WARN unless the app made the check
        required. With no ERROR line, and no window asked for, a service whose own lines
        carry no severity is a WARN: its errors can't be seen this way."""
        serving = self._cloud_run()
        revision = self.state.get("serving_revision")
        if not revision:
            now = serving.read(self)
            revision = now.revision if now else None
        if not revision:
            raise NotRun(
                "the serving revision couldn't be read (operator side)", code="operator"
            )
        since = _parse_time((self.record or {}).get("created_at"))
        window, shown = [f"--freshness={freshness or '2h'}"], ""
        lines = (
            'resource.type="cloud_run_revision" '
            f'AND resource.labels.service_name="{serving.service}" '
            f'AND resource.labels.revision_name="{revision}"'
        )
        if freshness is None:
            shown = " in the last 2h"
            if since is not None:
                # gcloud takes --freshness only with a filter that names no timestamp.
                window, shown = [], f" since {_iso(since)[:16]}Z"
                lines += f' AND timestamp>="{_iso(since)}"'

        def read(what: str, limit: int, fields: str, timeout: float) -> list[str]:
            argv = ["gcloud", "logging", "read", f"{lines} AND {what}"]
            argv += ["--limit", str(limit), *window, f"--format=value({fields})"]
            argv += ["--project", serving.project]
            result = self.command(argv, timeout=timeout, what="gcloud logging read")
            return result.stdout.splitlines()

        found = read("severity>=ERROR", 50, "logName", 120)
        names = [line.strip() for line in found if line.strip()]
        if names:
            short = sorted({urllib.parse.unquote(n.rsplit("/", 1)[-1]) for n in names})
            raise Failed(
                f"{len(names)} ERROR line(s) on {revision} ({', '.join(_safe_word(s) for s in short)}){shown}"
            )
        self.pass_(f"no ERROR lines on {revision}{shown}")
        if freshness is not None:
            return
        own = [
            f"projects/{serving.project}/logs/run.googleapis.com%2F{stream}"
            for stream in ("stdout", "stderr")
        ]
        named = " OR ".join(f'logName="{name}"' for name in own)
        try:
            # The log's name first, so a line without a severity still prints one.
            found = read(f"({named})", 20, "logName,severity", 30)
        except Outcome:
            return  # it says nothing, and the first read stands
        entries = [line.partition("\t") for line in found if line.strip()]
        if entries and all(
            name in own and severity.strip() in ("", "DEFAULT")
            for name, _, severity in entries
        ):
            self.warn(
                f"no ERROR lines on {revision}{shown}, but the service's own log lines carry no "
                "severity: this sees only platform and request errors"
            )

    # Output.

    def _emit(self, status: str, check_id: str, detail: str = "") -> None:
        line = f"{status:<8}{check_id}" + (f": {detail}" if detail else "")
        print(self.redactor(line), file=self.out, flush=True)

    def _result(
        self,
        check_id,
        status,
        detail="",
        *,
        tier=None,
        part="fast",
        required=True,
        impact=None,
        started=None,
        code=None,
    ):
        tier = tier or check_id.split(".", 1)[0]
        if not required and status == FAIL:
            status = WARN
        if (
            code
            in (
                "limited",
                "feature.upstream",
                "feature.unclassified",
                "feature.in-flight",
                "cleanup.incomplete",
            )
            and detail
            and not detail.startswith(f"{code}: ")
        ):
            detail = f"{code}: {detail}"
        result = Result(
            id=check_id,
            tier=tier,
            required=required,
            status=status,
            detail=self.redactor(detail),
            impact=self.app.impact_for("cleanup" if part == "cleanup" else tier, impact)
            if status == FAIL
            else None,
            duration_ms=int(
                ((self.clock.now() - started) if started is not None else 0) * 1000
            ),
            part=part,
            code=code,
        )
        self.results.append(result)
        self._emit(status, check_id, result.detail)
        if result.impact:
            self._emit("IMPACT", result.impact)
        return result

    # Running checks.

    def _as_outcome(self, error: BaseException) -> Outcome:
        fx = self._fx
        if (
            isinstance(error, (Unreachable, OverBudget))
            and fx is not None
            and fx.sending
            and fx.app_run_id is None
            and self.http.lost > fx.lost_mark
        ):
            return NotRun(
                "the billable call's answer was lost: the run may have started (`submitting`)",
                code="cleanup.incomplete",
            )
        if isinstance(error, Outcome):
            return error
        if isinstance(error, Unreachable):
            if error.origin == self.issuer_origin and not self.app.under_test:
                return NotRun(f"blocked by slauth: {error.kind}", code="slauth")
            return Failed(f"{host_of(error.origin)}: {error.kind}")
        raise error

    def _classify(self, fn) -> tuple[str, str, str | None]:
        """Run `fn` and read its status: what it set with pass_/warn (PASS when nothing),
        or what it raised, by the decision table."""
        self._status = None
        try:
            fn()
        except (Outcome, Unreachable) as error:
            outcome = self._as_outcome(error)
            return outcome.status, outcome.detail, outcome.code
        status, detail = self._status or (PASS, "")
        return status, detail, None

    def _run(
        self,
        check_id,
        tier,
        fn,
        *,
        part="fast",
        required=True,
        impact=None,
        cleanup=None,
        keep_fail=False,
    ):
        """One check, reported. A cleanup (`cleanup`, by default in the cleanup part) that
        can't finish, or finishes past its budget, is NOTRUN cleanup.incomplete
        (`keep_fail`: slauth's own controls stay FAIL in slauth's smoke), and an uncaught
        error there is reported and kept for exit 2; elsewhere an uncaught error stops the
        run."""
        cleanup = part == "cleanup" if cleanup is None else cleanup
        started = self.clock.now()
        try:
            status, detail, code = self._classify(fn)
        except (Exception, SystemExit) as error:
            if not cleanup:
                raise
            self.uncaught = self.uncaught or error
            status, detail, code = NOTRUN, f"an uncaught {type(error).__name__}", None
        status, detail, code = self._in_budget(status, detail, code)
        if self.args.drill_fail == check_id:
            status, detail, code = FAIL, "synthetic FAIL (--drill-fail)", None
        incomplete = cleanup and status not in (PASS, WARN)
        if incomplete and not (status == FAIL and keep_fail):
            status, code = NOTRUN, "cleanup.incomplete"
        return self._result(
            check_id,
            status,
            detail,
            tier=tier,
            part=part,
            required=required,
            impact=impact,
            started=started,
            code=code,
        )

    def _in_budget(self, status, detail, code):
        """A check that passed only after its part's budget ran out is NOTRUN (budget)."""
        deadline = self.http.deadline
        if status in (PASS, WARN) and deadline and self.clock.now() > deadline:
            return NOTRUN, "it ended after the time budget ran out", "budget"
        return status, detail, code

    def _run_check(self, check: Check) -> None:
        self._current = check
        try:
            self._run(
                check.id,
                check.tier,
                lambda: check.fn(self),
                required=check.required,
                impact=check.impact,
            )
        finally:
            self._current = None

    def _select(self) -> list[Check]:
        for tier in MINIMUM_TIERS:
            declared = [c for c in self.app.checks if c.tier == tier]
            for env in self.app.envs if declared else ():
                if not any(
                    not c.since and (not c.profiles or env in c.profiles)
                    for c in declared
                ):
                    raise KitError(
                        f"the {tier} tier has no check without `since` in {env}: it is never dropped"
                    )
        tag = parse_tag(self.tag)
        older = self._before_adoption()
        chosen = []
        self._too_old = []  # the build checks the tag drops, and the release each needs
        for check in self.app.checks:
            if check.profiles and self.env_name not in check.profiles:
                continue
            if tag is not None and check.since and tag < parse_tag(check.since):
                if check.tier == "build":
                    self._too_old.append((check, check.since))
                continue
            if older and not (
                check.tier in MINIMUM_TIERS
                or (check.tier == "build" and not check.since)
            ):
                if check.tier == "build":
                    self._too_old.append((check, self.app.adopted))
                continue
            chosen.append(check)
        return chosen

    def _before_adoption(self) -> bool:
        """A tag older than the app's adoption of the kit (`App.adopted`): it runs the
        minimum tiers only, and never the feature."""
        tag = parse_tag(self.tag)
        return bool(
            tag is not None and self.app.adopted and tag < parse_tag(self.app.adopted)
        )

    def _sign_in_dropped(self, selected: list[Check]) -> bool:
        """The tag is too old for every check that signs in (`selected`: what it left),
        where a current one signs in: the kit's own sign-in still runs, or a complete run,
        a rollback's smoke say, would PASS with slauth's login down. A feature counts, with
        --no-feature too (that smoke's flag), but not in `local`, where it is off. Not in
        an app that never signs in, nor a partial run that leaves `signin` out."""
        if any(c.tier in SIGNED_IN_TIERS for c in selected):
            return False
        declared = any(
            c.tier in SIGNED_IN_TIERS
            and (not c.profiles or self.env_name in c.profiles)
            for c in self.app.checks
        )
        feature = (
            self.app.feature is not None
            and self.env_name != "local"
            and self._before_adoption()
        )
        return (declared or feature) and self._wanted("signin.slauth", "signin")

    def _filter(self, checks: list[Check]) -> list[Check]:
        def names(value):
            return {n.strip() for n in (value or "").split(",") if n.strip()}

        only, skip = names(self.args.only), names(self.args.skip)
        known = set(TIERS) | {c.id for c in self.app.checks} | set(KIT_CHECKS)
        if self.app.feature:
            known.add(self.app.feature.id)
        unknown = (only | skip) - known
        if unknown:
            raise KitError(
                f"--only/--skip name no tier or check: {', '.join(sorted(unknown))}"
            )
        self.partial = bool(only or skip)
        self._only, self._skip = only, skip
        kept = []
        for check in checks:
            if self._wanted(check.id, check.tier):
                kept.append(check)
            elif skip and (check.id in skip or check.tier in skip):
                self._skipped.append(check)
        return kept

    def _wanted(self, check_id: str, tier: str) -> bool:
        if self._only and check_id not in self._only and tier not in self._only:
            return False
        return not (check_id in self._skip or tier in self._skip)

    # Credentials.

    def _load_credentials(self, *, setup: bool = False) -> None:
        if self.args.credential_stdin:
            if setup:
                raise KitError(
                    "--setup writes back, and --credential-stdin is read-only"
                )
            self.source = StdinCredential(self.stdin)
        else:
            source = self.app.credentials or SmokeUsersFile(environ=self.environ)
            if isinstance(source, SmokeUsersFile):
                source.resolve(self.main_checkout)
            self.source = source
        if setup and not self.source.can_write():
            raise KitError(
                f"--setup writes back, and the {self.source.name} can't be written"
            )
        if setup and isinstance(self.source, SmokeUsersFile):
            if not self.source.exists() and self.environ.get("SMOKE_EMAIL"):
                raise KitError(
                    f"--setup needs {self.source.path.name}: it writes back what it makes, and "
                    "SMOKE_EMAIL and SMOKE_PASSWORD give it nowhere to keep it. Create it private "
                    f"first: install -m 600 /dev/null {self.source.path}"
                )
            self.source.validate()
        try:
            credential = self.source.load(self.env_name)
        except KitError:
            # For `local` only, SMOKE_EMAIL and SMOKE_PASSWORD stand in for a missing file or
            # table (never for a file the kit refused).
            stand_in = (
                self.env_name == "local"
                and not setup
                and self.environ.get("SMOKE_EMAIL")
            )
            if not (
                stand_in
                and isinstance(self.source, SmokeUsersFile)
                and not self._has_table()
            ):
                raise
            self.source = EnvCredential(self.environ)
            credential = self.source.load(self.env_name)
        if not isinstance(credential, dict):
            raise KitError("the credential source answered something other than fields")
        self.credential = credential
        self._register_secrets(credential)

    def _register_secrets(self, fields: dict) -> None:
        """Keep a credential's secret fields out of every output: the kit's own names, any
        name holding `secret`, and the app's (App.secret_fields), in a sub-table too."""
        named = {*SECRET_FIELDS, *self.app.secret_fields}
        for key, value in _flatten(fields).items():
            if key in named or key.split(".")[-1] in named or "secret" in key:
                self.redactor.secret(value)

    def _has_table(self) -> bool:
        if not self.source.exists():
            return False
        return isinstance(self.source.validate().get(self.env_name), dict)

    def _require_fields(self, tiers) -> None:
        needed = ["email", "password"]
        for tier in tiers:
            needed += list(self.app.fields.get(tier, ()))
        flat = _flatten(self.credential)
        missing = sorted({f for f in needed if not flat.get(f)})
        if missing:
            raise KitError(
                f"the credential for {self.env_name} lacks {', '.join(missing)} (from the {self.source.name})"
            )

    def _slauth_for(self, credential: dict, label: str) -> Slauth:
        totp_state = None
        if credential.get("totp_secret"):
            digest = hashlib.sha256(
                str(credential.get("email", "")).strip().lower().encode()
            ).hexdigest()[:16]
            name = f"totp-{self.env_name}-{digest}"
            path = self.state_dir.ensure() / name
            used = self.state_dir._file(name)
            if used != path and used.exists():  # the last step an older kit used
                _atomic_write(path, used.read_bytes())
            totp_state = str(path)

        def refused(who):
            self.refused_users.add(who)
            return self.app.under_test and len(self.refused_users) >= 2

        return Slauth(
            self.http if label == "main" else self.http.sibling(),
            self.issuer,
            user=credential,
            cookie=self.env.cookie,
            under_test=self.app.under_test,
            totp_state=totp_state,
            on_refused=refused,
            label=label,
            max_sign_ins=1,
            moved=(self.env.url, self.url)
            if self.args.url and self.env_name == "local"
            else None,
        )

    def slauth_for(self, table: str) -> Slauth:
        """A second smoke user (a sub-table, `mfa`) with its own cookie jar: one client
        per table for the run, which cleanup signs out (`cleanup.signout.<table>`) after
        revoking its tokens and disconnecting its connectors."""
        if table in self.others:
            return self.others[table]
        credential = self.credential.get(table)
        if not isinstance(credential, dict):
            raise NotRun(f"no [{self.env_name}.{table}] user in the credentials")
        self.others[table] = self._slauth_for(credential, table)
        return self.others[table]

    # The modes.

    def execute(self) -> int:
        args = self.args
        modes = [
            (args.setup, self._setup_mode),
            (args.record, self._record_mode),
            (args.deployed, self._deployed_mode),
            (args.incident, lambda: self._incident(*args.incident)),
            (args.feature_reconciled, self._reconciled_mode),
            (args.abandon, self._abandon_mode),
            (args.superseded, self._superseded_mode),
        ]
        chosen = [mode for on, mode in modes if on]
        if len(chosen) > 1:
            raise KitError(
                "--setup, --record, --deployed, --incident, --feature-reconciled, --abandon and "
                "--superseded are separate steps"
            )
        if args.feature and args.no_feature:
            raise KitError("--feature and --no-feature can't be used together")
        if args.report_only and not args.record:
            raise KitError("--report-only goes with --record")
        if (args.workflow_run or args.attempt) and not args.deployed:
            raise KitError("--workflow-run and --attempt go with --deployed")
        deployed_env = self.env_name in ("staging", "production")
        if args.url:
            if deployed_env:
                raise KitError(
                    "--url is for local only; staging and production have fixed URLs"
                )
            if not is_local_host(
                host_of(args.url), _local_hosts(self.app)
            ) or urllib.parse.urlsplit(args.url).scheme not in ("http", "https"):
                raise KitError("--url must be a local http(s) origin (a refused host)")
        if args.drill_fail and self.env_name != "staging":
            raise KitError("--drill-fail is for staging only")
        if args.confirm and not deployed_env:
            raise KitError("--confirm is for staging and production")
        if args.superseded and args.expect_revision is None:
            raise KitError("--superseded needs --expect-revision: the revision it made")
        if args.expect_revision is not None:
            if not deployed_env:
                raise KitError("--expect-revision is for staging and production")
            if chosen and not (args.deployed or args.superseded):
                raise KitError(
                    "--expect-revision goes with --deployed, --superseded or a smoke run"
                )
            self._expect_revision(args.expect_revision)
        if args.record_id is not None:
            if chosen and not (args.deployed or args.abandon or args.superseded):
                raise KitError(
                    "--record-id goes with --deployed, --abandon, --superseded or a smoke run"
                )
            if not re.fullmatch(
                rf"deploy-{self.env_name}-v[0-9]{{4}}(\.[0-9]+){{2,3}}-[0-9]{{8}}T[0-9]{{6}}Z",
                args.record_id,
            ):
                raise KitError(
                    f"--record-id is the id --record printed: deploy-{self.env_name}-<tag>-<UTC time>"
                )
        if deployed_env and not (args.setup or args.incident or args.abandon):
            if not args.tag:
                raise KitError(f"--tag is required for {self.env_name}")
            if not is_release_tag(args.tag):
                raise KitError("--tag is a release tag, vYYYY.MM.DD[.N]")
        return chosen[0]() if chosen else self._smoke()

    def _preflight(self) -> None:
        """Before any check: slauth's discovery must answer, or no failure of the app could
        be told apart from the operator's own network (exit 2)."""
        try:
            with self.http.within(READ_BUDGET):
                self.http.request(
                    "GET",
                    self.issuer + "/.well-known/openid-configuration",
                    headers={"Accept": "application/json"},
                )
        except (Unreachable, OverBudget) as error:
            kind = (
                error.kind
                if isinstance(error, Unreachable)
                else f"no full answer in {int(READ_BUDGET)}s"
            )
            raise KitError(
                f"slauth's discovery at {host_of(self.issuer)} is unreachable ({kind}): "
                "nothing was tested, since no failure could be told from your own network"
            ) from None

    def _smoke(self) -> int:
        selected = self._select()
        checks = self._filter(selected)
        drill = self.args.drill_fail
        if drill and drill not in {c.id for c in checks} | set(KIT_CHECKS):
            raise KitError(f"--drill-fail {drill} names no check in this run")
        tiers = {c.tier for c in checks}
        if self.args.feature and self.app.feature and self._before_adoption():
            raise KitError(
                f"--feature: {self.tag} is older than this app's adoption of the smoke "
                f"({self.app.adopted}), which runs the minimum tiers only"
            )
        feature = (
            self.app.feature
            if self.app.feature
            and self._wanted(self.app.feature.id, "feature")
            and not self._before_adoption()
            else None
        )
        runs_feature = (
            feature is not None
            and not self.args.no_feature
            and (self.env_name != "local" or self.args.feature)
        )
        signs_in = (
            bool(tiers & set(SIGNED_IN_TIERS))
            or runs_feature
            or self._sign_in_dropped(selected)
        )
        with self.state_dir.run_lock(self.app.name, self.env_name):
            self._expect_at_start()
            if signs_in:
                self._load_credentials()
                self._require_fields(tiers | ({"feature"} if runs_feature else set()))
                self.slauth = self._slauth_for(self.credential, "main")
            self._match_record()
            if self.args.feature:
                self._refuse_in_flight()
            self._preflight()
            print(
                self.redactor(
                    f"smoke {self.app.name} {self.env_name} {self.tag or 'untagged'} {self.url} "
                    f"(kit {KIT_VERSION}, run {self.run_id})"
                ),
                file=self.out,
                flush=True,
            )
            try:
                self._fast(checks, signs_in)
                self._feature_part(feature)
                self._cleanup_part()
            except (Exception, SystemExit, KeyboardInterrupt) as error:
                # Any error (a SystemExit or Ctrl-C too) is exit 2, after cleanup.
                again = isinstance(error, KeyboardInterrupt) and self.interrupted
                if again and error is not self.interrupted:
                    raise  # a second Ctrl-C, in the feature's cleanup: stop at once
                self.uncaught = error
                self._cleanup_part()
            try:
                return self._finish()
            except KeyboardInterrupt as error:
                self.uncaught = error  # the summary may hold a verdict already
                return self._finish()

    def _say_too_old(self, checks: list[Check]) -> None:
        """The wanted build checks an old --tag drops are named, never silently gone. In
        `local`, where nothing else ties the running build to --tag, a run left with none
        (`checks`: what runs) is no pass."""
        untied = self.env_name == "local" and not any(c.tier == "build" for c in checks)
        for check, first in self._too_old:
            if self._wanted(check.id, check.tier):
                why = f"not run: --tag {self.tag} is older than {first}"
                if untied:
                    why += f": nothing ties the running build to --tag {self.tag}"
                self._result(check.id, NOTRUN if untied else SKIP, why, tier=check.tier)

    def _fast(self, checks: list[Check], signs_in: bool) -> None:
        self.http.deadline = self.started + self.app.fast_budget
        for check in self._skipped:
            self._result(check.id, SKIP, "--skip", tier=check.tier)
        self._say_too_old(checks)
        for check in checks:
            if check.tier in NO_CREDENTIAL_TIERS:
                self._run_check(check)
        stopped = None
        if signs_in:
            self._run("signin.slauth", "signin", self._sign_in)
            admin = self._run("signin.not-admin", "signin", self._not_admin)
            # An admin (FAIL), or a live session whose admin status is unknown, stops this
            # user's checks. A refused sign-in has no session: they run (slauth's second
            # user, with its own check, makes two refusals a FAIL).
            live = self.slauth.session_cookie() is not None
            if admin.status == FAIL or (admin.status != PASS and live):
                stopped = f"not run: signin.not-admin is {admin.status}, so nothing runs as this user"
        for tier in (*SIGNED_IN_TIERS, "logs"):
            for check in checks:
                if check.tier != tier:
                    continue
                if stopped:
                    self._result(
                        check.id, NOTRUN, stopped, tier=tier, required=check.required
                    )
                else:
                    self._run_check(check)
        self.http.deadline = None
        self._still_serves()  # before the feature may spend: it runs only on a PASS
        fast = [r for r in self.results if r.part == "fast"]
        self.fast_verdict = _verdict(fast)
        counts = _counts(fast)
        sign_ins = self.slauth.sign_ins if self.slauth else 0
        self._emit(
            "RESULT",
            f"fast {self.fast_verdict}: {counts}; {sign_ins} sign-in{'s' if sign_ins != 1 else ''}; "
            f"{self.clock.now() - self.started:.1f}s",
        )

    def _sign_in(self) -> None:
        self.slauth.sign_in()
        self.state["identity"] = self.slauth.identity
        self.pass_(f"signed in ({self.slauth.sign_ins} password sign-in)")

    def _not_admin(self) -> None:
        if not self.slauth.identity:
            raise NotRun("needs the sign-in, which didn't succeed")
        self.slauth.not_admin()
        self.pass_("admin: false")

    # --expect-revision: the revision this deploy made.

    def _expect_revision(self, name: str) -> None:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,99}", name):
            raise KitError("--expect-revision names one revision (is it empty?)")
        if self.env.serving is None:
            raise KitError(
                "--expect-revision: this environment declares no way to read what serves"
            )
        if any(c.id == REVISION_CHECK for c in self.app.checks):
            raise KitError(
                f"--expect-revision reports as {REVISION_CHECK}, an id this app's own check has"
            )
        self.expected_revision = name

    def _expect_at_start(self) -> None:
        """Before any sign-in, the expected revision must serve. A confirmation run without
        the flag takes the failed run's, and another one is refused."""
        if self.args.confirm:
            failure = self._failure() or {}
            name = failure.get("expected_revision")
            if name and self.expected_revision not in (None, name):
                raise KitError(
                    f"--confirm {self.args.confirm}: the failed run expected {name}, not {self.expected_revision}"
                )
            if name:
                self._expect_revision(name)
        if not self.expected_revision:
            return
        now, self.generation = self._serving_now()
        if now is None:
            raise KitError(
                "what serves couldn't be read (gcloud signed out? split traffic?): nothing was tested"
            )
        if now != self.expected_revision:
            raise self._another_serves(now, "nothing was tested")

    def _serving_now(self) -> tuple[str | None, int | None]:
        """The revision serving now (None when it can't be read, for whatever reason: an
        error here must not lose the run's verdict or its feature state), and the service's
        generation, when its reader knows one."""
        try:
            with self.http.aside(1):  # an app's /version, whatever the checks have used
                now = self._serving()
                return (
                    getattr(now, "revision", None) or None,
                    getattr(now, "generation", None),
                )
        except Exception:  # noqa: BLE001 - unreadable, which credits no pass
            return None, None

    def _still_serves(self) -> bool:
        """Whether the expected revision still serves (True without --expect-revision).
        Another one serving supersedes the run, for good: no further read, and no check's
        PASS or FAIL counts. A read that fails is tried once more; failing again, it credits
        no PASS, and leaves a FAIL as it is. So does the expected revision serving a service
        that changed since the run started (its generation): traffic may have left between
        two reads and come back."""
        if not self.expected_revision:
            return True
        if self.superseded_by:
            return False
        now, generation = self._serving_now()
        end = self.http.deadline  # a scenario's leaves its cleanup time after it
        if now is None and (end is None or self.clock.now() + BUSY_DELAY < end):
            # One slip mustn't cost a paid pass.
            self.clock.sleep(BUSY_DELAY)
            now, generation = self._serving_now()
        changed = None not in (generation, self.generation) and (
            generation != self.generation
        )
        if now == self.expected_revision and not changed:
            return True
        if now == self.expected_revision:
            if not self.service_changed:
                self.service_changed = self.revision_unread = True
                self.results = [r for r in self.results if r.id != REVISION_CHECK]
                self._result(
                    REVISION_CHECK,
                    NOTRUN,
                    f"the service changed during this run, so traffic may have left {now} and "
                    "come back: no pass is credited",
                    code="changed",
                )
        elif now:
            self.superseded_by = now
            # In place of an earlier read's `operator`: one result per id.
            self.results = [r for r in self.results if r.id != REVISION_CHECK]
            self._result(
                REVISION_CHECK,
                NOTRUN,
                f"{now} serves now, not {self.expected_revision}: another deploy took over during this run",
                code="superseded",
            )
        elif not self.revision_unread:
            self.revision_unread = True
            self._result(
                REVISION_CHECK,
                NOTRUN,
                "what serves couldn't be read again, so no pass is credited (operator side)",
                code="operator",
            )
        return False

    def _last_look(self) -> None:
        """The last read, before the verdict: the PASS line, or a fast part that is no pass
        (`build.revision` is in it)."""
        if not self.expected_revision:
            return
        if self._still_serves() and not self.revision_unread:
            self._result(
                REVISION_CHECK, PASS, f"{self.expected_revision} served at every read"
            )
        if self.superseded_by and self.unattributed:
            # What served when the scenario ended couldn't be read: now it is in doubt.
            held = "outcome" if self.feature_state.get("state") == "done" else None
            self._feature_state(
                **({held: NOTRUN} if held else {}), known_outcome=None, superseded=True
            )
            self.feature_verdict = NOTRUN
        self.fast_verdict = _verdict([r for r in self.results if r.part == "fast"])

    def _another_serves(self, now: str, outcome: str) -> KitError:
        """What serves isn't the expected revision, and how this deploy's record closes,
        when the one that holds the lock is known to be this deploy's."""
        record, mine = self._held_record()
        target = (record.get("serving") or {}).get("revision")
        abandon = self._bound("--abandon", record.get("id"))
        releases = (
            f"--abandon releases this deploy's lock: {self._cmd(*abandon.split())}"
        )
        what, close = "another deploy took over", ""
        if record and now == target and record.get("deployed"):
            what = (
                "the recorded target serves (this deploy served, and was rolled back)"
            )
            close = f"The owner decides what happens next. {releases}"
        elif record and now == target:
            what = "the recorded target serves (it was rolled back, or never served)"
            close = (
                f"If {self.expected_revision} never served, {abandon} releases its lock; if it "
                "served and traffic was moved back, the owner decides"
            )
        elif record.get("deployed"):
            close = releases
        elif record:
            close = (
                f"Close its record with {self._bound('--superseded', record['id'])}, "
                "the same --tag and --expect-revision"
            )
        if not mine:  # maybe another deploy's: nothing is said of closing it
            close = ""
        # The way out is a line of its own: a line is cut at 300 characters.
        return KitError(
            f"{what}: {now} serves, not {self.expected_revision}; {outcome}"
            + (f"\n{close}" if close else "")
        )

    def _held_record(self) -> tuple[dict, bool | None]:
        """The record that holds the deploy lock, of this app and tag ({} for none), and
        whether it is this deploy's: the one --record-id names; one deployed as the expected
        revision; or one not deployed yet, unless that revision was created before it (an
        earlier deploy's; None when that can't be read)."""
        held = _read_json(self.state_dir.deploy_lock_path(self.env_name)) or {}
        found = [r for _, r in self._tag_records() if r.get("id") == held.get("record")]
        if not found:
            return {}, False
        record, name = found[0], self.expected_revision
        if self.args.record_id:
            mine = record["id"] == self.args.record_id
        elif record.get("deployed"):
            mine = record["deployed"].get("revision") == name
        elif isinstance(self.env.serving, CloudRun):
            before = self._made_before(self.env.serving.revision(self, name), record)
            mine = None if before is None else not before
        else:
            mine = True
        return ({} if mine is False else record), mine

    def _expected(self) -> list[str]:
        """The flag, for every smoke command printed for this deploy."""
        name = self.expected_revision
        return ["--expect-revision", name] if name else []

    def _this_deploy(self) -> list[str]:
        """The flags that tie a re-run to this deploy, whatever is deployed before it runs."""
        record_id = (self.record or {}).get("id")
        return [*self._expected(), *(["--record-id", record_id] if record_id else [])]

    # The feature.

    def _recorded_outcome(self) -> str | None:
        """The feature outcome this deploy's record holds."""
        state = self.feature_state or {}
        if state.get("state") == "done":
            return state.get("outcome")
        # Still in flight, its FAIL already known.
        return state.get("known_outcome") if _in_flight(state) else None

    def _feature_part(self, feature: Feature | None) -> None:
        self.feature_verdict = None
        if feature is None:
            return
        state = self.feature_state or {}
        recorded = self._recorded_outcome()
        settles = "; a run without --no-feature settles it" if self._settles() else ""

        def stop(verdict, status, detail):
            self.feature_verdict = verdict
            self._result(feature.id, status, detail, part="feature")

        def inherit(why):
            if recorded == FAIL and self._incident_unopened():
                unopened = (
                    "no incident follows it (its run stopped first): it opens "
                    + (
                        "once the fast failure is settled"
                        if self.fast_verdict == V_FAIL
                        else "now"
                    )
                )
                stop(FAIL, FAIL, f"{why}, and {unopened}")
            else:
                stop(recorded or NOTRUN, SKIP, why)

        if self.args.no_feature:
            inherit(
                f"--no-feature; recorded outcome: {recorded or 'none (NOTRUN)'}{settles}"
            )
        elif self.env_name == "local" and not self.args.feature:
            stop(None, SKIP, "off locally (--feature runs it)")
        elif self.fast_verdict != V_PASS:
            why = "not run: the fast tiers didn't all pass, so nothing is spent"
            if self.superseded_by:
                why = "not run: another deploy took over, so nothing is spent"
            if recorded == FAIL:  # known already, and this run can't change it
                inherit(f"{why}; recorded outcome: FAIL")
            else:
                stop(NOTRUN, NOTRUN, why)
        elif self.env_name != "local" and self.record is None and not self.args.feature:
            why = "no deployment record matches this deploy (--feature runs it anyway)"
            stop(NOTRUN, NOTRUN, why)
        elif _in_flight(state):
            self._reconcile(feature, state)
        elif self._cleanup_due(state) and not self._clean_again(feature, state):
            if self.args.feature:  # its state would replace the one still to clean up
                why = "no new scenario: the last one's cleanup isn't confirmed (feature.cleanup)"
                if recorded == FAIL:  # it still stands, and this run can't change it
                    inherit(f"{why}; recorded outcome: FAIL")
                else:
                    stop(NOTRUN, NOTRUN, why)
            else:
                inherit(f"already ran for this deploy; recorded outcome: {recorded}")
        elif recorded and not self.args.feature:
            inherit(f"already ran for this deploy; recorded outcome: {recorded}")
        elif other := next(self._in_flight_elsewhere(), None):
            # A new scenario waits for every earlier one: NOTRUN, and the rest stands.
            self.feature_verdict = NOTRUN
            self._result(
                feature.id,
                NOTRUN,
                f"no new scenario: {_in_flight_note(other)}",
                part="feature",
                code="feature.in-flight",
            )
        else:
            self._run_feature(feature)

    def _anothers(self, state: dict) -> bool:
        """The recorded scenario is another smoke user's, or may be (this run has no
        identity): nothing of it is asked about or deleted as this one, who might see no
        such object and call it gone. A record of kits 1 to 4 names nobody."""
        subject = state.get("subject")
        return bool(subject) and subject != getattr(self.slauth, "identity", None)

    def _cleanup_due(self, state: dict) -> bool:
        """A scenario that ended, whose cleanup wasn't confirmed. It is run again only for an
        app with a `reconcile`: only such an app's cleanup works from a recorded `fx`."""
        feature = self.app.feature
        return (
            state.get("state") == "done"
            and state.get("cleanup") == "incomplete"
            and feature is not None
            and feature.reconcile is not None
        )

    def _settles(self) -> bool:
        """A run of this deploy without --no-feature would settle what its record holds: a
        scenario in flight (`reconcile`) or a cleanup due. It starts no other scenario:
        `_feature_part` reconciles the one and, once `done`, inherits its outcome."""
        state, feature = self.feature_state or {}, self.app.feature
        return (
            self.record is not None
            and feature is not None
            and feature.reconcile is not None
            and (_in_flight(state) or self._cleanup_due(state))
            and not self._anothers(state)
        )

    def _recorded_fx(self, feature: Feature, state: dict) -> FeatureContext:
        """A recorded scenario's `fx`: its name, app run id and journal, never this run's."""
        fx = FeatureContext(self, feature)
        fx.name, fx.app_run_id = state.get("name"), state.get("app_run_id")
        fx.ids = list(state.get("journal") or [])
        return fx

    def _clean_again(self, feature: Feature, state: dict) -> bool:
        """The cleanup of a scenario that ended, tried again: whether it is confirmed now.
        The recorded outcome stays as it is (what the scenario left was there meanwhile, so
        it never becomes a PASS)."""
        if self._anothers(state):
            self._result(
                "feature.cleanup",
                NOTRUN,
                f"{_safe_word(state.get('name'))} belongs to another smoke user: a person cleans "
                f"up as that user, then {self._reconciled(state)}",
                part="feature",
                code="cleanup.incomplete",
            )
            return False
        cleaned = self._feature_cleanup(feature, self._recorded_fx(feature, state))
        if cleaned.status not in (PASS, WARN):
            return False
        self._feature_state(cleanup="done")
        return True

    def _reconciled(self, state: dict) -> str:
        return _reconciled_command(self.tag, state, (self.record or {}).get("id"))

    def _incident_unopened(self) -> bool:
        """A production deploy (not report-only) with no incident: a feature FAIL it
        recorded was saved before its incident was, so a run that stopped in between left
        it with none. Not in a confirmation run, which answers for the fast failure, nor
        once another deploy took over."""
        if self.args.confirm or self.superseded_by:
            return False
        return self._no_incident()

    def _no_incident(self) -> bool:
        """This production deploy's record would have an incident for a FAIL, and has none."""
        record = self.record
        if self.env_name != "production" or record is None or record.get("report_only"):
            return False
        return not any(
            i.get("record") == record.get("id") for _, i in self.state_dir.incidents()
        )

    def _feature_records(self) -> list[tuple[Path, dict]]:
        """Every record of this app and environment that can hold a feature state: the
        deployment records and the forced scenarios' own."""
        found = [
            *self.state_dir.records(self.env_name),
            *self.state_dir.forced(self.env_name),
        ]
        return [(path, r) for path, r in found if r.get("app") == self.app.name]

    def _in_flight_elsewhere(self):
        """Every record of this app and environment, deployment or forced, other than the
        matched one, whose scenario may still be in flight."""
        mine = self.record.get("id") if self.record else None
        for _, record in self._feature_records():
            if record.get("id") != mine and _in_flight(record.get("feature")):
                yield record

    def _refuse_in_flight(self) -> None:
        """--feature starts a new scenario: refused (exit 2) while any scenario of this app
        and environment, for any tag, may still be in flight."""
        for _, record in self._feature_records():
            if _in_flight(record.get("feature")):
                raise KitError(f"--feature is refused: {_in_flight_note(record)}")

    def _forced_record(self) -> None:
        """A forced scenario that no deployment record matches keeps its state and
        journal in a record of its own, so a lost run leaves evidence the next sees."""
        now = self.clock.time()
        tag = self.tag if is_release_tag(self.tag) else "untagged"
        record_id = f"feature-{self.env_name}-{tag}-{_stamp(now)}-{self.run_id}"
        record = {
            "schema": 1,
            "id": record_id,
            "app": self.app.name,
            "environment": self.env_name,
            "tag": self.tag,
            "created_at": _iso(now),
            "forced": True,
            "feature": None,
        }
        self.state_dir.ensure()
        path = self.state_dir.path / f"{record_id}.json"
        self._save(path, record, exclusive=True)
        self.forced_path = path
        self._emit(
            "INFO",
            self.app.feature.id,
            f"no deployment record matches: this scenario's state is kept in {self.state_dir.show(path)}",
        )

    def _reconcile(self, feature: Feature, state: dict) -> None:
        """An earlier scenario still in flight: the app's `reconcile`, inside the feature's
        budget (an answer past it counts for nothing), else a person. Its `fx` is that
        scenario's (the recorded name, app run id and journal), never this run's; ABSENT
        counts only with a recorded name. An answer that ends the scenario runs its
        cleanup, bound to that `fx`, before `done` is recorded: a FAIL is this run's FAIL,
        and a cleanup that isn't confirmed makes a PASS NOTRUN (cleanup.incomplete), as
        does --expect-revision's revision no longer serving; it is then run again by the
        next run (`_clean_again`). Another smoke user's scenario is a person's. A FAIL
        already known (`known_outcome`) stands, whatever the job did since, and once it is recorded
        `done` it is the deploy's final outcome."""
        fid = feature.id
        outcome, late, fx = None, False, None
        known = state.get("known_outcome") == FAIL  # an earlier run found it FAIL
        superseded = state.get("superseded")  # another deploy took over while it ran
        anothers = self._anothers(state)
        if feature.reconcile is not None and not anothers:
            fx = self._recorded_fx(feature, state)
            self.http.deadline = fx.wait_until
            # As a scenario: its own cleanup's reserve, and the final cleanup's.
            self.http.start_phase(
                feature.poll + FEATURE_REQUESTS, reserve=2 * CLEANUP_REQUESTS
            )
            try:
                outcome = feature.reconcile(self, fx, dict(state))
            except (Outcome, Unreachable):
                outcome = None
            finally:
                self.http.deadline = None
            late = self.clock.now() > fx.wait_until
            if outcome == ABSENT and not fx.name:
                outcome = None
        if outcome in (PASS, FAIL, NOTRUN, ABSENT) and not late:
            found = NOTRUN if outcome == ABSENT else outcome
            outcome = FAIL if known else found
            self._result(
                fid,
                FAIL if outcome == FAIL else SKIP,
                f"reconciled from the record: {found}"
                + ("" if found == outcome else ", but an earlier run found it FAIL"),
                part="feature",
            )
            cleaned = self._feature_cleanup(feature, fx)
            serves = self._still_serves()
            if outcome == PASS and not (serves and cleaned.status in (PASS, WARN)):
                outcome = NOTRUN
            superseded = superseded or bool(self.superseded_by)
            if superseded and not known:  # found on another revision, maybe
                outcome = NOTRUN
            mark = {"superseded": True} if superseded else {}
            self.unattributed = not (serves or superseded or known)
            if fx.uncertain:  # the job may still run: it stays in flight, guarding
                outcome = FAIL if outcome == FAIL else NOTRUN
                self._feature_state(
                    note="cleanup.incomplete: the run may still be in flight",
                    known_outcome=outcome,  # a FAIL a retry can still report
                    **mark,
                )
            else:
                self._feature_state(
                    state="done",
                    outcome=outcome,
                    reconciled=True,
                    cleanup=self._unconfirmed(feature, cleaned),
                    **mark,
                )
            self.feature_verdict = outcome
            return
        self.feature_verdict = FAIL if known else NOTRUN
        self._result(
            fid,
            FAIL if known else NOTRUN,
            ("an earlier run already found this scenario FAIL; " if known else "")
            + ("the reconcile ended after its budget: " if late else "")
            + ("it belongs to another smoke user; " if anothers else "")
            + f"a scenario for this deploy is still `{state.get('state')}` ({_safe_word(state.get('name'))}, "
            f"app run {_safe_word(state.get('app_run_id'))}); a person reconciles it, then "
            + self._reconciled(state),
            part="feature",
            code="cleanup.incomplete" if late and not known else None,
        )

    def _run_feature(self, feature: Feature) -> None:
        fid = feature.id
        fx = FeatureContext(self, feature)
        started = self.clock.now()
        # It leaves two reserves: its own cleanup's and the final cleanup's.
        self.http.start_phase(
            feature.poll + FEATURE_REQUESTS, reserve=2 * CLEANUP_REQUESTS
        )
        self._emit(
            "INFO",
            fid,
            f"{feature.describe or fx.name}; budget {int(feature.budget // 60)}m, declared cost {feature.cost}",
        )
        # The scenario's requests stop `cleanup_reserve` before the budget's end: cleanup's time.
        self.http.deadline = fx.wait_until
        if feature.precheck:
            status, detail, code = self._classify(lambda: feature.precheck(self, fx))
            if status not in (PASS, WARN):
                # Nothing was created or spent: no state is recorded.
                self._result(
                    fid, status, detail, part="feature", code=code, started=started
                )
                self.feature_verdict = status if status in (FAIL, NOTRUN) else NOTRUN
                self.http.deadline = None
                self._feature_result_line(started)
                return
        if self.record_path is None:
            self._forced_record()
        self._feature_state(
            state="reserved",
            run=self.run_id,
            name=fx.name,
            journal=[],
            app_run_id=None,
            outcome=None,
            known_outcome=None,  # an earlier scenario's, never this one's
            superseded=None,
            note=None,
            cleanup=None,
            subject=self.slauth.identity,
        )

        def scenario():
            detail = feature.scenario(self, fx)
            if fx.sending and fx.app_run_id is None:
                raise NotRun(
                    "the scenario returned without the app's run id (`fx.submitted`): "
                    "its job may still be running",
                    code="cleanup.incomplete",
                )
            fx.terminal = True  # it returned: it saw the job end
            self.pass_(str(detail) if detail else "done")

        self._fx = fx
        error = None
        try:
            status, detail, code = self._in_budget(*self._classify(scenario))
            emitted = any(r.id == fid for r in self.results)
            if not (fx.reported and status != PASS) and not (
                status == PASS and emitted
            ):
                self._result(
                    fid, status, detail, part="feature", code=code, started=started
                )
        except BaseException as caught:
            error = caught
            if isinstance(caught, KeyboardInterrupt):
                self.interrupted = caught
            raise
        finally:
            self._end_feature(feature, fx, started, error)

    def _end_feature(
        self, feature: Feature, fx: FeatureContext, started, error
    ) -> None:
        """The feature's cleanup (after an uncaught error too, inside the budget), then its
        state. Once `submitting()` was called it stays `submitting` or `submitted` unless
        the app answered `submitted` with its run id and then a terminal result or a
        confirmed cleanup says the run is over; a FAIL is then kept beside the state
        (`known_outcome`), so a later run still reports it. Otherwise `done`, and after an
        uncaught error (`error`) its outcome is NOTRUN, never inherited as a pass. `done`
        guards nothing, so a cleanup that wasn't confirmed is kept beside it (`cleanup`)."""
        self._fx = None
        cleaned = self._feature_cleanup(feature, fx)
        statuses = [
            r.status for r in self.results if r.part == "feature" and r.required
        ]
        if error is not None:
            statuses.append(NOTRUN)
        outcome = FAIL if FAIL in statuses else NOTRUN if NOTRUN in statuses else PASS
        # An interrupt (Ctrl-C) isn't held up by the read: with --expect-revision, its
        # outcome is nobody's.
        read = error is None or isinstance(error, (Exception, SystemExit))
        serves = not read or self._still_serves()
        self.unattributed = not serves and not self.superseded_by
        unknown = bool(self.superseded_by or (self.expected_revision and not read))
        mark = {"superseded": True} if unknown else {}
        if unknown or (not serves and outcome == PASS):
            # It may have run on another revision. Neither is credited: a FAIL saved here
            # could open an incident, and a rollback, when this revision serves again.
            outcome = NOTRUN
        self.feature_verdict = outcome
        self.measured_cost = fx.measured_cost
        confirmed = feature.cleanup is not None and cleaned.status in (PASS, WARN)
        over = fx.app_run_id is not None and (fx.terminal or confirmed)
        if fx.sending and (fx.uncertain or not over):
            self._feature_state(
                note="cleanup.incomplete: the run may still be in flight",
                # Only a FAIL is known already; a pass waits for the job's end.
                known_outcome=FAIL if outcome == FAIL else None,
                **mark,
            )
        else:
            self._feature_state(
                state="done",
                outcome=outcome,
                measured_cost=fx.measured_cost,
                error=type(error).__name__ if error is not None else None,
                cleanup=self._unconfirmed(feature, cleaned),
                **mark,
            )
        self._feature_result_line(started)

    @staticmethod
    def _unconfirmed(feature: Feature, cleaned: Result) -> str | None:
        """What `done` keeps of its cleanup: "incomplete" is run again by a later run."""
        failed = feature.cleanup is not None and cleaned.status not in (PASS, WARN)
        return "incomplete" if failed else None

    def _feature_cleanup(self, feature: Feature, fx: FeatureContext) -> Result:
        """`feature.cleanup`, bound to `fx` (a scenario's, or a reconciled one's recorded
        name, app run id and journal): inside the feature's budget, with its own request
        cap and the final cleanup's reserve kept. Not PASS: NOTRUN cleanup.incomplete."""
        self.http.deadline = fx.deadline
        self.http.start_phase(CLEANUP_REQUESTS, reserve=CLEANUP_REQUESTS)

        def cleanup():
            detail = feature.cleanup(self, fx) if feature.cleanup else None
            if fx.uncertain:
                raise NotRun(fx.uncertain, code="cleanup.incomplete")
            self.pass_(str(detail) if detail else "done")

        try:
            return self._run(
                "feature.cleanup", "feature", cleanup, part="feature", cleanup=True
            )
        finally:
            self.http.deadline = None

    def _feature_result_line(self, started: float) -> None:
        mine = [r for r in self.results if r.part == "feature"]
        took = self.clock.now() - started
        self._emit(
            "RESULT",
            f"feature {_part_verdict(self.feature_verdict)}: {_counts(mine)}; {int(took // 60)}m{int(took % 60):02d}s",
        )

    def _feature_state(self, **changes) -> None:
        """The feature's state, kept in the matched deployment record, or in a forced
        scenario's own record (`_forced_record`)."""
        state = dict(self.feature_state or {})
        state.update(changes)
        state["updated_at"] = _iso(self.clock.time())
        self.feature_state = state
        path = self.record_path or self.forced_path
        if path is not None:
            record = _read_json(path) or {}
            record["feature"] = state
            self._save(path, record)
            if path == self.record_path:
                self.record = record

    # Cleanup and the verdict.

    def _cleanup_part(self) -> None:
        self.http.deadline = self.clock.now() + CLEANUP_BUDGET
        self.http.start_phase(CLEANUP_REQUESTS)
        for step in reversed(list(self._cleanups)):

            def once(step=step):
                try:
                    step[1]()
                except KeyboardInterrupt:
                    raise  # not ended: the cleanup after this Ctrl-C runs it again
                except BaseException:
                    self._cleanups.remove(step)
                    raise
                self._cleanups.remove(step)

            self._run(step[0], step[0].split(".", 1)[0], once, part="cleanup")
        # A second user's client first (`cleanup.<step>.<table>`), the main one last.
        for table, slauth in self.others.items():
            self._sign_off(slauth, f".{table}")
        if self.slauth is not None:
            self._sign_off(self.slauth, "")
        self.http.deadline = None

    def _sign_off(self, slauth: Slauth, suffix: str) -> None:
        """One client's refresh tokens revoked, its connectors disconnected, and its
        session signed out (any session cookie, even one whose sign-in answered no
        identity)."""

        def revoke():
            live = _live(slauth)
            for tokens in live:
                slauth.revoke(tokens)
            self.pass_(f"{len(live)} refresh token(s) revoked, each refused after")

        def disconnect():
            pairs = list(slauth.connectors)
            for client, audience in pairs:
                slauth.disconnect(client, audience)
            self.pass_(f"{', '.join(c for c, _ in pairs)} disconnected")

        def sign_out():
            slauth.sign_out()
            self.pass_("signed out of slauth; the old session cookie is refused")

        keep = self.app.under_test
        for check_id, due, step in (
            ("cleanup.revoke", lambda: _live(slauth), revoke),
            ("cleanup.disconnect", lambda: slauth.connectors, disconnect),
            (
                "cleanup.signout",
                lambda: (
                    (slauth.identity or slauth.session_cookie() is not None)
                    and not slauth.signed_out
                ),
                sign_out,
            ),
        ):
            if due():
                self._run(
                    check_id + suffix, "cleanup", step, part="cleanup", keep_fail=keep
                )

    def _finish(self) -> int:
        if self.uncaught is None:
            self._last_look()
        parts = [self.fast_verdict or V_NOT_A_PASS]
        if self.feature_verdict is not None:
            parts.append(_part_verdict(self.feature_verdict))
        parts.append(_verdict([r for r in self.results if r.part == "cleanup"]))
        verdict = (
            V_FAIL
            if V_FAIL in parts
            else V_NOT_A_PASS
            if V_NOT_A_PASS in parts
            else V_PASS
        )
        note = ""
        if verdict == V_PASS and self.partial:
            verdict, note = V_NOT_A_PASS, " (a partial run is never a pass)"
        if self.superseded_by:  # a FAIL too: it may be the other revision's
            verdict = V_NOT_A_PASS
            note = " (another deploy took over during the run)"
        if self.uncaught is not None:
            self._disarm()
            self._write_summary(None, EXIT_CANT_START)
            print(_error_line(self.uncaught, self.redactor), file=self.err, flush=True)
            interrupted = isinstance(self.uncaught, KeyboardInterrupt)
            why = "was interrupted" if interrupted else "stopped on an error"
            self._emit("RESULT", f"no verdict: the run {why} (exit 2)")
            ran = (self.feature_state or {}).get("run") == self.run_id
            # --feature starts a new scenario whatever the record holds.
            again = ", without --feature (its scenario ran)" * bool(
                ran and self.args.feature
            )
            self._say_next(
                f"exit 2: interrupted, so nothing is a verdict. Run the same command again{again}; never act on it."
                if interrupted
                else f"exit 2: nothing is a verdict. Fix the smoke or its setup and re-run{again}; never act on it."
            )
            return EXIT_CANT_START
        self._emit("RESULT", verdict + note)
        code = EXIT_CODES[verdict]
        path = self._write_summary(verdict, code)
        self._next(verdict, path)
        self._release_deploy_lock()
        return code

    def _disarm(self) -> None:
        """An incident this run opened before it stopped (Ctrl-C while its steps printed)
        never acts by itself: whoever stopped it is there, as for any message."""
        if self.opened is None:
            return
        incident_id = self.opened["id"]
        path = self.state_dir.incident_path(incident_id)
        incident = _read_json(path) or {}
        if incident.get("state") not in ("armed", "alerting"):
            return
        self._set_incident(path, incident, "discussing", "its run was stopped")
        self._say_next(
            f"incident {incident_id} is open, and discussing: start no clock. Nothing rolls back by itself; "
            "report it, and the owner decides.",
            f"`{self._cmd('--incident', incident_id, 'discussing')}` says how an ordered rollback starts.",
        )

    def _summary_path(self) -> Path:
        """--json's, or one per environment and tag. A late run of an earlier deploy never
        replaces a newer one's (record ids of one environment and tag sort by time): its
        summary gets a name of its own."""
        if self.args.json:
            return Path(self.args.json)
        name = f"{self.env_name}-{self.tag or 'untagged'}"
        path = self.state_dir.ensure() / f"{name}.json"
        mine = (self.record or {}).get("id")
        newest = (_read_json(self.state_dir._file(path.name)) or {}).get("record")
        if not (mine and newest and mine < newest):
            return path
        late = path.with_name(f"{name}-{self.run_id}.json")
        self._emit(
            "INFO",
            "summary",
            f"{self.state_dir.show(late)}: {path.name} is a later deploy's, and stays",
        )
        return late

    def _write_summary(self, verdict, code) -> Path:
        path = self._summary_path()
        feature = self.app.feature
        deployed = (self.record or {}).get("deployed")
        summary = {
            "schema": 1,
            "app": self.app.name,
            "environment": self.env_name,
            "tag": self.tag,
            "url": self.url,
            "kit": KIT_VERSION,
            "run": self.run_id,
            "started_at": _iso(self.started_wall),
            "duration_ms": int((self.clock.now() - self.started) * 1000),
            "verdict": verdict,
            "verdicts": {
                "fast": self.fast_verdict,
                "feature": _part_verdict(self.feature_verdict)
                if self.feature_verdict
                else None,
            },
            "exit_code": code,
            "sign_ins": self.slauth.sign_ins if self.slauth else 0,
            "requests": self.http.count,
            "partial": self.partial,
            "expected_revision": self.expected_revision,
            "record": self.record.get("id") if self.record else None,
            "deployed": {
                key: deployed.get(key)
                for key in ("revision", "workflow_run", "attempt")
            }
            if deployed
            else None,
            "feature": None
            if feature is None
            else {
                "declared_cost": feature.cost,
                "budget_s": int(feature.budget),
                "measured_cost": self.measured_cost,
                "state": (self.feature_state or {}).get("state"),
                "outcome": (self.feature_state or {}).get("outcome"),
            },
            "checks": [
                {
                    "class" if k == "code" else k: v
                    for k, v in dataclasses.asdict(r).items()
                }
                for r in self.results
            ],
        }
        path.parent.mkdir(parents=True, exist_ok=True)
        _write_json(path, summary, self.redactor, limit=300)
        return path

    # Deployment records.

    def _serving(self) -> Serving | None:
        reader = self.env.serving
        return reader.read(self) if reader is not None else None

    def _tag_records(self) -> list[tuple[Path, dict]]:
        """This app's records of the tag: one checkout may hold two apps'."""
        here = (self.app.name, self.tag)
        return [
            (path, record)
            for path, record in self.state_dir.records(self.env_name)
            if (record.get("app"), record.get("tag")) == here
            and not record.get("abandoned")
        ]

    def _rollback_command(self, **values) -> str:
        """The rollback, filled in. `service` goes only to a command that names it: an app's
        own `render` may take the older values alone."""
        rollback = self.app.rollback
        if "{service}" in rollback.command:
            if not isinstance(self.env.serving, CloudRun):
                raise KitError(
                    "Rollback.command names {service}, and this environment declares no CloudRun"
                )
            values["service"] = self.env.serving.service
        return rollback.render(self.env_name, **values)

    def _recorded_target(self, record: dict) -> Serving | None:
        """The rollback target the record read before the deploy, and whether its
        revision is still ready."""
        if not record.get("serving"):
            return None
        target = Serving.from_record(record["serving"])
        if target.revision and self.env.serving is not None:
            target.ready = self.env.serving.revision_ready(self, target.revision)
        return target

    def _match_record(self) -> None:
        """The deployment record this run belongs to: by tag and the serving revision, the
        newest. Only the one --record-id names (else nothing is tested), or the failed run's
        for --confirm: a later deploy may have put the same revision in service, and its lock
        and its feature aren't this run's."""
        self._find_record()
        wanted = self.args.record_id
        if wanted and (self.record or {}).get("id") != wanted:
            raise KitError(
                f"{wanted} isn't an open record of what serves (closed, another tag's, or never "
                "--deployed?): nothing was tested"
            )

    def _find_record(self) -> None:
        records = self._tag_records() if self.env_name != "local" and self.tag else []
        only = self.args.record_id
        if self.args.confirm:
            failed = (self._failure() or {}).get("record")
            if None not in (only, failed) and only != failed:
                raise KitError(
                    f"--confirm {self.args.confirm}: the failed run was {failed}'s, not {only}'s: nothing was tested"
                )
            only = only or failed
        if only:
            records = [(path, r) for path, r in records if r.get("id") == only]
        if not records:
            return
        revision = None
        if self.env.serving is not None:
            # The expected one was just seen serving (`_expect_at_start`).
            revision = self.expected_revision or getattr(
                self._serving(), "revision", None
            )
            if not revision:
                return
        for path, record in reversed(records):
            deployed = record.get("deployed") or {}
            if self.env.serving is None or deployed.get("revision") == revision:
                self.record_path, self.record = path, record
                self.feature_state = record.get("feature")
                return

    def _save(self, path: Path, value: dict, *, exclusive: bool = False) -> None:
        _write_json(path, value, self.redactor, exclusive=exclusive)

    def _bound(self, flag: str, record_id) -> str:
        """`flag` bound to its record, where the kit knows it: a later deploy may hold the
        lock by the time a person runs it."""
        return f"{flag} --record-id {_safe_word(record_id, 120)}" if record_id else flag

    def _must_hold(self, record_id: str) -> None:
        """The deploy lock names `record_id`, or nothing is changed."""
        lock = self.state_dir.deploy_lock_path(self.env_name)
        other = (_read_json(lock) or {}).get("record")
        if other == record_id:
            return
        if other:
            who = f"{_safe_word(other, 120)} does"
        elif lock.exists():
            who = "it is empty or unreadable; --abandon without --record-id removes it"
        else:
            who = "it is held by nothing: closed already"
        raise KitError(
            f"{record_id} doesn't hold the deploy lock ({who}): nothing is changed"
        )

    def _set_incident(self, path: Path, incident: dict, state: str, why: str) -> None:
        incident["state"] = state
        incident.setdefault("history", []).append(
            {"at": _iso(self.clock.time()), "event": why, "state": state}
        )
        self._save(path, incident)

    def _holds_lock(self, record: dict) -> bool:
        lock = self.state_dir.deploy_lock_path(self.env_name)
        held = (_read_json(lock) or {}).get("record")
        return bool(held) and held == record.get("id")

    def _release_deploy_lock(self) -> None:
        if self.record is not None and self._holds_lock(self.record):
            with contextlib.suppress(FileNotFoundError):
                self.state_dir.deploy_lock_path(self.env_name).unlink()

    def _say_safe(self, safe: bool, reasons) -> None:
        self._say("RECORD", *_safe_lines(safe, reasons))

    def _record_mode(self) -> int:
        if self.env_name == "local":
            raise KitError("--record is for staging and production")
        with self.state_dir.run_lock(self.app.name, self.env_name):
            lock = self.state_dir.deploy_lock_path(self.env_name)
            if lock.exists():
                held = (_read_json(lock) or {}).get("record")
                raise KitError(
                    f"a deploy of {self.env_name} is recorded and not yet smoked ({_safe_word(held, 120)}): "
                    f"finish it with the smoke, or, if it never served, {self._bound('--abandon', held)}"
                )
            serving = self._serving()
            target_tag = serving.tag if serving else None
            rollback = self.app.rollback
            safe, reasons = safe_alone(
                self, rollback, self.env_name, serving=serving, new_tag=self.tag
            )
            if running := self._running_reasons():
                safe, reasons = False, [*reasons, *running]
            command = rollback and self._rollback_command(
                target_tag=target_tag,
                target_revision=serving.revision if serving else None,
                new_tag=self.tag,
            )
            commits = git_log(self, target_tag, self.tag)
            now = self.clock.time()
            record_id = f"deploy-{self.env_name}-{self.tag}-{_stamp(now)}"
            record = {
                "schema": 1,
                "id": record_id,
                "app": self.app.name,
                "environment": self.env_name,
                "tag": self.tag,
                "created_at": _iso(now),
                "report_only": bool(self.args.report_only),
                "serving": serving.as_record() if serving else None,
                "rollback": {
                    "command": command,
                    "safe_alone": safe,
                    "reasons": reasons,
                },
                "commits": commits,
                "deployed": None,
                "feature": None,
            }
            self.state_dir.ensure()
            path = self.state_dir.record_path(record_id)
            self._save(path, record, exclusive=True)
            self._save(
                lock, {"record": record_id, "created_at": _iso(now)}, exclusive=True
            )
            self._say(
                "RECORD",
                f"{record_id} ({self.state_dir.show(path)}); the deploy lock is held until the smoke's verdict",
                f"finish it by its id: --deployed, --superseded and --abandon take --record-id {record_id}",
                f"serving: {target_tag or 'unknown tag'}, revision {(serving.revision if serving else None) or 'unknown'}",
                f"rollback: {command or 'none declared'}",
            )
            self._say_safe(safe, reasons)
            if self.args.report_only:
                self._emit(
                    "RECORD",
                    "report only: a failure is reported with the command, and arms no clock",
                )
            if commits is None:
                self._emit(
                    "RECORD",
                    "a rollback would undo: unknown (the serving tag isn't known here)",
                )
            else:
                self._say(
                    "RECORD",
                    f"a rollback would undo {len(commits)} commit(s) ({target_tag}..{self.tag}):",
                    *(f"  {line}" for line in commits),
                )
            return 0

    def _latest_record(self):
        """The record --deployed is for: the one --record-id names, or without it the
        tag's latest."""
        records = self._tag_records()
        if wanted := self.args.record_id:
            for path, record in records:
                if record.get("id") == wanted:
                    if not record.get("deployed"):
                        self._must_hold(wanted)
                    return path, record
            raise KitError(
                f"{wanted} isn't an open record of {self.app.name} {self.env_name} {self.tag} "
                "(another tag's, or abandoned?): nothing is recorded as deployed"
            )
        if not records:
            raise KitError(
                f"no deployment record for {self.env_name} {self.tag}: run --record first"
            )
        return records[-1]

    def _deploy_run(self, record: dict) -> dict:
        """The workflow run and attempt `deployed` holds. A repeated --deployed keeps what
        it leaves out (another run's attempt isn't this one's), and changes nothing once the
        record's smoke is over: its result would be credited to a run it never tested."""
        given = {
            "workflow_run": self.args.workflow_run,
            "attempt": self.args.attempt,
        }
        # As the record holds them, so that a repeat compares equal.
        given = {k: self.redactor(v, None) for k, v in given.items() if v}
        before = record.get("deployed") or {}
        if before and not self._holds_lock(record):
            changed = [k for k, v in given.items() if v != before.get(k)]
            if changed:
                flags = " and ".join(f"--{k.replace('_', '-')}" for k in changed)
                raise KitError(
                    f"{record['id']} is deployed already and no longer holds the deploy lock "
                    f"(its smoke is over), and {flags} isn't what it recorded: nothing is changed"
                )
        if given.get("workflow_run") not in (None, before.get("workflow_run")):
            before = {}
        return {k: given.get(k) or before.get(k) for k in ("workflow_run", "attempt")}

    def _deployed_mode(self) -> int:
        with self.state_dir.run_lock(self.app.name, self.env_name):
            path, record = self._latest_record()
            serving = self._serving()
            if self.env.serving is not None and not getattr(serving, "revision", None):
                raise KitError(
                    "what serves couldn't be read (gcloud signed out? split traffic?)"
                )
            new_revision = serving.revision if serving else None
            before = (record.get("serving") or {}).get("revision")
            redeploy = serving is not None and before and new_revision == before
            if redeploy and not (
                self.args.record_id and self.expected_revision == before
            ):
                line = "the recorded target still serves: the deploy didn't move traffic; nothing to smoke"
                if serving.tag == self.tag and self.expected_revision in (None, before):
                    line += (
                        f"\nIf this deploy redeployed {before} itself and has ended, say so: "
                        f"{self._bound('--deployed', record['id'])} --expect-revision {before}"
                    )
                raise KitError(line)
            if self.expected_revision and new_revision != self.expected_revision:
                raise self._another_serves(
                    new_revision, "nothing is recorded as deployed"
                )
            serving_tag = serving.tag if serving else None
            if serving_tag != self.tag:
                what = (
                    f"{_safe_word(serving_tag)}, not {self.tag}"
                    if serving_tag
                    else f"not known to be {self.tag}"
                )
                why = getattr(serving, "why", None) or "by /version or its image digest"
                raise KitError(
                    f"what serves is {what} ({why}): nothing is recorded as deployed"
                )
            earlier = (record.get("deployed") or {}).get("revision")
            if earlier and earlier != new_revision:
                raise KitError(
                    f"{record['id']} is already deployed as {_safe_word(earlier)}: a second "
                    "deploy of one record is refused (record it again)"
                )
            deploy_run = self._deploy_run(record)
            record["deployed"] = {
                "revision": new_revision,
                "digest": serving.digest if serving else None,
                "deployed_digest": serving.deployed_digest if serving else None,
                **deploy_run,
                "at": (record.get("deployed") or {}).get("at")
                or _iso(self.clock.time()),
                # The target is the new revision too, so this is never safe alone.
                **({"redeploy": True} if redeploy else {}),
            }
            self.record = record
            safe, reasons = self._safe_now(None)
            if self.app.rollback:
                target = record.get("serving") or {}
                record["rollback"]["command"] = self._rollback_command(
                    target_tag=target.get("tag"),
                    target_revision=target.get("revision"),
                    new_tag=self.tag,
                    new_revision=new_revision,
                )
            record["rollback"].update(safe_alone=safe, reasons=reasons)
            self._save(path, record)
            self._emit(
                "RECORD",
                f"{record['id']}: deployed {new_revision or 'unknown revision'}",
            )
            self._say_safe(safe, reasons)
            return 0

    def _abandon_mode(self) -> int:
        """Close the record that holds the deploy lock, which --record-id or --tag must name:
        a bare --abandon may come late, and close a later deploy's. One whose record file is
        gone is only a lock to release."""
        with self.state_dir.run_lock(self.app.name, self.env_name):
            lock = self.state_dir.deploy_lock_path(self.env_name)
            wanted = self.args.record_id
            if wanted:
                self._must_hold(wanted)
            if not lock.exists():
                raise KitError(f"no deploy of {self.env_name} holds the deploy lock")
            held = (_read_json(lock) or {}).get("record")
            if not held:
                lock.unlink()
                self._emit(
                    "RECORD",
                    "the deploy lock was empty or unreadable: removed (no record was changed)",
                )
                return 0
            name = _safe_word(held, 120)
            mine = [
                (path, record)
                for path, record in self.state_dir.records(self.env_name)
                if record.get("id") == held
            ]
            if any(record.get("app") != self.app.name for _, record in mine):
                raise KitError(
                    f"{name} is no record of {self.app.name}: nothing is changed"
                )
            # With `root=` (a test) a bare one is taken, as kit 5 did: apps' own tests rely on it.
            if self.state_dir.legacy and not (wanted or self.tag):
                bound = self._bound("--abandon", held).split()
                raise KitError(
                    f"{name} holds the deploy lock: nothing is changed. If that is the deploy "
                    f"that never served: {self._cmd(*bound)}"
                )
            if self.tag and not str(held).startswith(
                f"deploy-{self.env_name}-{self.tag}-"
            ):
                raise KitError(
                    f"{name} holds the deploy lock, and isn't {_safe_word(self.tag)}'s: "
                    "nothing is changed"
                )
            for path, record in mine:
                record["abandoned"] = _iso(self.clock.time())
                self._save(path, record)
            lock.unlink()
            self._emit(
                "RECORD",
                f"{name} abandoned; the deploy lock is released"
                + ("" if mine else " (its record is gone, so none was changed)"),
            )
            return 0

    def _superseded_mode(self) -> int:
        """The recorded deploy's revision (--expect-revision) served, and another replaced
        it before --deployed ran: close its record, never smoked, and release the deploy
        lock. It is marked `abandoned` too, which every kit skips."""
        mine = self.expected_revision
        with self.state_dir.run_lock(self.app.name, self.env_name):
            lock = self.state_dir.deploy_lock_path(self.env_name)
            if self.args.record_id:
                self._must_hold(self.args.record_id)
            held = _read_json(lock) or {}
            for _, r in self.state_dir.records(self.env_name):
                if (
                    r.get("id") == held.get("record")
                    and (r.get("app"), r.get("tag")) == (self.app.name, self.tag)
                    and (r.get("superseded") or {}).get("revision") == mine
                ):  # stopped after the record was saved, before the lock went
                    lock.unlink()
                    self._emit(
                        "RECORD",
                        f"{r['id']} was closed already; the deploy lock is released",
                    )
                    return 0
            records = [
                (path, r)
                for path, r in self._tag_records()
                if r.get("id") == held.get("record")
            ]
            if not records:
                raise KitError(
                    f"no recorded deploy of {self.env_name} {self.tag} holds the deploy lock"
                )
            path, record = records[0]
            if record.get("deployed"):
                raise KitError(
                    f"{record['id']} has its deployed revision already: --superseded is for one that --deployed never saw"
                )
            serving = self._serving()
            now = getattr(serving, "revision", None)
            if not now:
                raise KitError(
                    "what serves couldn't be read (gcloud signed out? split traffic?)"
                )
            target = (record.get("serving") or {}).get("revision")
            if now == mine:
                raise KitError(
                    f"{mine} still serves: run {self._bound('--deployed', record['id'])} "
                    "(the same --tag and --expect-revision), then the smoke"
                )
            if now == target:
                raise KitError(
                    f"the recorded target {now} serves: this deploy never served "
                    f"({self._bound('--abandon', record['id'])}), or was rolled back (the owner decides)"
                )
            if mine == target:
                raise KitError(
                    f"{mine} is the recorded target, not the revision this deploy made (a redeploy "
                    f"of it that was replaced: {self._bound('--abandon', record['id'])})"
                )
            if any(  # a repeated command must not close a later deploy of the same tag
                mine
                in (
                    (r.get("superseded") or {}).get("revision"),
                    (r.get("deployed") or {}).get("revision"),
                )
                for _, r in self.state_dir.records(self.env_name)
                if r.get("app") == self.app.name
            ):
                raise KitError(
                    f"{mine} is another record's revision, not {record['id']}'s: nothing is closed"
                )
            reader = self.env.serving
            unread = f"the revision {mine} couldn't be read (gcloud signed out? another name?)"
            if isinstance(reader, CloudRun):
                self._made_since(reader.revision(self, mine), mine, record, unread)
            elif (
                not isinstance(reader, VersionEndpoint)  # it has no revisions to read
                and reader.revision_ready(self, mine) is None
            ):
                raise KitError(unread)
            recorded = any(
                (r.get("deployed") or {}).get("revision") == now
                and (r.get("app"), r.get("tag")) == (self.app.name, serving.tag)
                and not r.get("abandoned")
                for _, r in self.state_dir.records(self.env_name)
            )
            at = _iso(self.clock.time())
            record["superseded"] = {
                "at": at,
                "revision": mine,
                "by_revision": now,
                "by_tag": serving.tag,
            }
            record["abandoned"] = at
            self._save(path, record)
            lock.unlink()
            self._say(
                "RECORD",
                f"{record['id']}: superseded; {mine} was replaced by {now} ({serving.tag or 'unknown tag'})",
                f"{self.tag} was never smoked in {self.env_name}; the deploy lock is released",
                f"{now} has a deployment record of its own: smoke it as that deploy"
                if recorded
                else f"{now} has no deployment record of its own: its smoke reports, and arms nothing",
            )
            return 0

    @staticmethod
    def _made_before(revision, record: dict) -> bool | None:
        """Whether the revision was created before the record was written; None when either
        time can't be told."""
        made = None
        if isinstance(revision, dict):
            made = _parse_time(
                (revision.get("metadata") or {}).get("creationTimestamp")
            )
        recorded = _parse_time(record.get("created_at"))
        return None if made is None or recorded is None else made < recorded

    def _made_since(self, revision, name: str, record: dict, unread: str) -> None:
        """A revision made before the record was written is an earlier deploy's, maybe of
        the same tag, and closes nothing. No slack for a clock that differs: a deploy takes
        longer than that, and a wrong refusal costs only a look."""
        if not isinstance(revision, dict):
            raise KitError(unread)
        before = self._made_before(revision, record)
        if before is None:
            raise KitError(
                f"when {name} was created couldn't be told from {record['id']}'s time: nothing is closed"
            )
        if before:
            raise KitError(
                f"{name} was created before {record['id']} was recorded: it is an earlier deploy's, "
                "so nothing is closed. --expect-revision names the revision this deploy made"
            )

    def _reconciled_mode(self) -> int:
        """The scenario a person reconciled (`--scenario`: its name, or its record's id),
        of this tag and still in flight, is recorded done: NOTRUN, or FAIL when an earlier
        run had found it FAIL, which stands. One that ended with its cleanup still due is
        recorded cleaned up, its outcome unchanged. Bound to that one scenario: a later one
        of the same tag is never cleared by an earlier inspection."""
        wanted = self.args.scenario
        if not wanted:
            raise KitError(
                "--feature-reconciled needs --scenario <name>: the scenario you reconciled, as its NEXT line names it"
            )
        with self.state_dir.run_lock(self.app.name, self.env_name):
            found = [
                (path, record)
                for path, record in self._feature_records()
                if record.get("tag") == self.tag
                and (
                    _in_flight(record.get("feature"))
                    or self._cleanup_due(record.get("feature") or {})
                )
                and wanted == (record["feature"].get("name") or record.get("id"))
            ]
            if not found:
                raise KitError(
                    f"no feature of this deploy named {_safe_word(wanted)} is `submitting` or `submitted`: "
                    "nothing to reconcile (it changed, or was reconciled already)"
                )
            for path, record in found:
                if not _in_flight(record["feature"]):
                    record["feature"]["cleanup"] = "done"
                    self._save(path, record)
                    self._emit(
                        "RECORD",
                        f"{record['id']}: the feature's cleanup is recorded done (by a person); its "
                        "outcome is unchanged",
                    )
                    continue
                known = record["feature"].pop("known_outcome", None) == FAIL
                record["feature"].update(
                    state="done",
                    outcome=FAIL if known else NOTRUN,
                    reconciled=_iso(self.clock.time()),
                )
                self._save(path, record)
                self._emit(
                    "RECORD",
                    f"{record['id']}: the feature is recorded done "
                    + (
                        "(FAIL, reconciled by a person): an earlier run found it FAIL, which stands"
                        if known
                        else "(NOTRUN, reconciled by a person)"
                    ),
                )
            return 0

    def _setup_mode(self) -> int:
        with self.state_dir.run_lock(self.app.name, self.env_name):
            self._load_credentials(setup=True)
            flat = _flatten(self.credential)
            if not flat.get("email") or not flat.get("password"):
                raise KitError(f"--setup needs email and password in [{self.env_name}]")
            self._preflight()
            self.slauth = self._slauth_for(self.credential, "main")
            try:
                with self.http.within(SETUP_BUDGET):
                    self._setup_steps()
            finally:
                self._cleanup_part()
            ok = all(r.status in (PASS, SKIP) for r in self.results)
            self._emit("RESULT", f"setup {'PASS' if ok else 'FAIL'}")
            return 0 if ok else EXIT_CANT_START

    def _setup_steps(self) -> None:
        """Sign in, check the user isn't an admin (before anything changes), write
        `subject`, then the app's own onboarding (which writes back what it mints with
        `run.save_credential`)."""

        def subject():
            if self.credential.get("subject") == self.slauth.identity:
                self.pass_("subject already recorded")
                return
            self.save_credential({"subject": self.slauth.identity})
            self.pass_("subject written")

        steps = [
            ("setup.signin", self._sign_in),
            ("setup.not-admin", self._not_admin),
            ("setup.subject", subject),
        ]
        if self.app.setup:
            steps.append(("setup.app", lambda: self.app.setup(self)))
        for check_id, fn in steps:
            if self._run(check_id, "signin", fn).status != PASS:
                return

    # The failure procedure (3.8): the normative text.

    def _say(self, status: str, *lines: str) -> None:
        for text in lines:
            self._emit(status, text)

    def _say_next(self, *lines: str) -> None:
        self._say("NEXT", *lines)

    def _cmd(self, *extra: str) -> str:
        return " ".join(["scripts/smoke.py", self.env_name, *extra])

    def _next(self, verdict: str, summary: Path) -> None:
        failed = verdict == V_FAIL
        if self.superseded_by:
            self._say_next(
                f"SUPERSEDED: another deploy (or a rollback) took over during this run: {self.superseded_by} serves now,",
                f"not {self.expected_revision}. Neither a pass nor a failure can be credited to this deploy ({self.tag}):",
                "no incident, no clock, and never a rollback on it.",
                "Report this run as superseded, with its RESULT lines, then smoke what serves now, with its own tag.",
            )
        elif verdict == V_PASS:
            where = summary.name if self.args.json else self.state_dir.show(summary)
            self._say_next(
                f"report the RESULT lines and the summary ({where}); nothing else to do"
            )
            if self.args.confirm:
                self._confirmation(verdict)
        elif self.env_name == "local":
            self._say_next(
                "don't deploy: fix it, or the owner decides"
                if failed
                else "don't deploy until a complete local run passes, or the owner says go"
            )
        elif self.env_name == "staging" and not self.args.drill_fail:
            if failed:
                self._say_next(
                    "staging: report the failure and leave the deploy as it is; production waits until a staging run passes"
                )
            else:
                self._not_a_pass()
        elif self.args.confirm:
            self._confirmation(verdict)
        elif failed:
            self._failed()
        else:
            self._not_a_pass()

    def _not_a_pass(self) -> None:
        notrun = [r for r in self.results if r.required and r.status == NOTRUN]
        retry = any("retry after" in r.detail for r in notrun)
        settles = self._settles()
        # On staging a scenario the fast tiers held back is still this deploy's one: without
        # it no re-run could pass. In production it waits for the owner's word.
        first = (
            self.env_name == "staging"
            and self.app.feature is not None
            and self.record is not None
            and not self.feature_state
            and not self.args.no_feature
        )
        again = ["--tag", self.tag, *([] if settles or first else ["--no-feature"])]
        settling = (
            "   Without --no-feature, it settles the scenario this deploy's record holds (its "
            "reconcile, or its cleanup again), and never starts another."
        )
        self._say_next(
            "NOT A PASS: nothing failed, but a required check didn't run. Never roll back on it.",
            "1. Report the NOTRUN ids and their causes:",
            *(f"     {r.id}: {r.detail}" for r in notrun),
            "2. Wait for the cause to clear: "
            + ("the Retry-After above, or " if retry else "")
            + "15 minutes.",
            f"3. Re-run once: {self._cmd(*again, *self._this_deploy())}",
            *([settling] if settles else []),
            "   Without --no-feature, it runs the feature, which hasn't run for this deploy, once."
            if first
            else "   The recorded feature outcome carries over; a feature that never ran isn't re-run without the owner's word.",
            "4. A FAIL on that re-run: report it and leave the deploy as it is. If it is still not a pass: report it, and production waits."
            if self.env_name == "staging"
            else "4. A definitive FAIL on that re-run starts the failure procedure its NEXT lines print. Still not a pass: report and leave.",
        )

    def _failed(self) -> None:
        failing = [r for r in self.results if r.required and r.status == FAIL]
        if self._after_rollback():
            return
        if not failing:
            ids = [
                i["id"]
                for _, i in self.state_dir.incidents()
                if self.record is not None and i.get("record") == self.record.get("id")
            ]
            self._say_next(
                "the FAIL is the feature outcome recorded for this deploy (--no-feature carries it);",
                "the session whose run recorded it follows the procedure that run printed, and reports this run.",
                "Any other session, or one that never saw that procedure: report this failure and push"
                + (
                    f", then run `{self._cmd('--incident', ids[-1], 'stopped')}`. A new session never wakes it."
                    if ids
                    else "."
                ),
            )
            return
        if self.record is None:
            self._say_next(
                "no deployment record matches what serves, so no rollback command is known: report the failure and the",
                "IMPACT lines to the owner. Nothing else happens.",
            )
            return
        if self.record.get("report_only"):
            command = (self.record.get("rollback") or {}).get("command")
            self._say_next(
                "report-only deploy: report the failure, the IMPACT lines and the rollback command:"
            )
            self._emit("COMMAND", command or "none declared")
            self._say_next("No clock: the smoke itself is unproven on this deploy.")
            return
        parts = {r.part for r in failing}
        if "feature" in parts and "fast" not in parts:
            self._open_incident(failing, "feature")
            return
        # A fast (or cleanup) FAIL arms nothing until a confirmation run reproduces it.
        tiers = sorted({r.tier for r in failing if r.part != "feature"} - {"cleanup"})
        tiers = tiers or ["signin"]
        failure = {
            "run": self.run_id,
            "app": self.app.name,
            "environment": self.env_name,
            "tag": self.tag,
            "record": self.record.get("id"),
            # What the confirmation runs again: never the feature, whose FAIL is recorded.
            "failing": [r.id for r in failing if r.part != "feature"],
            "tiers": tiers,
            "expected_revision": self.expected_revision,
            "at": _iso(self.clock.time()),
        }
        self.state_dir.ensure()
        self._save(self.state_dir.failure_path(self.run_id), failure)
        drill = ["--drill-fail", self.args.drill_fail] if self.args.drill_fail else []
        confirm = ["--only", ",".join(tiers), "--confirm", self.run_id, *drill]
        confirm += self._expected()
        self._say_next(
            "1. Confirm now: re-run the failed fast tiers once (one more sign-in):"
        )
        self._emit("COMMAND", self._cmd("--tag", self.tag, "--no-feature", *confirm))
        self._say_next(
            "   It reports a flake (no clock) if they pass, or opens the incident and prints the next steps if they fail."
        )

    def _after_rollback(self) -> bool:
        """A failure after this deploy was already rolled back (or is being): never a
        second rollback, at any age for the same deployment record. For a smoke of the
        tag it rolled back to, within a day, unless that smoke matches a record created
        after the incident closed (`rolled-back` or `stopped`): a fresh recorded deploy of
        that tag, once the incident is over, is a deploy like any other. A record from
        while the incident was open, or before it (what the rollback put back), stays
        covered, however often its smoke is run."""
        here = (self.app.name, self.env_name)
        record = self.record
        for path, incident in self.state_dir.incidents():
            opened = _parse_time(incident.get("opened_at")) or 0
            mine = record is not None and incident.get("record") == record.get("id")
            closed = _closed_at(incident)
            fresh = (
                record is not None
                and closed is not None
                and (_parse_time(record.get("created_at")) or 0) > closed
            )
            target = (
                incident.get("target_tag") == self.tag
                and self.clock.time() - opened <= 86400
                and not fresh
            )
            if (
                (incident.get("app"), incident.get("environment")) != here
                or not _rolled_back(incident)
                or not (mine or target)
            ):
                continue
            if incident.get("state") not in ("stopped", "rolled-back"):
                why = "a failure after the rollback"
                self._set_incident(path, incident, "stopped", why)
            self._say_next(
                f"incident {incident['id']} already rolled back (or is rolling back) this deploy: report this failure, "
                "push, and stop. Never a second rollback."
            )
            return True
        return False

    def _failure(self) -> dict | None:
        """The failed run of this environment and tag that --confirm names."""
        failure = _read_json(self.state_dir.failure_path(self.args.confirm)) or {}
        here = (self.env_name, self.tag)
        return (
            failure
            if (failure.get("environment"), failure.get("tag")) == here
            else None
        )

    def _confirmation(self, verdict: str) -> None:
        failure = self._failure()
        if not failure:
            self._say_next(
                f"--confirm {self.args.confirm}: no failed run of {self.env_name} {self.tag} by that id; report both runs, no clock"
            )
            return
        statuses = {r.id: r.status for r in self.results}
        original = failure.get("failing") or []
        again = [i for i in original if statuses.get(i) == FAIL]
        if again:
            if self._after_rollback():
                return
            if self.record is None or self.record.get("id") != failure.get("record"):
                self._say_next(
                    "the failure reproduced, but no deployment record matches what serves now: report both runs to the owner.",
                    "Nothing else happens.",
                )
                return
            self._open_incident([r for r in self.results if r.id in again], "fast")
            return
        if not self.revision_unread and all(statuses.get(i) == PASS for i in original):
            self._say_next(
                "the failure did not reproduce: report it to the owner as a flake, with both runs' RESULT lines",
                f"(run {failure['run']} and run {self.run_id}). Arm no clock.",
            )
        else:
            self._say_next(
                "the confirmation didn't run completely: report both runs to the owner. No clock; never roll back on it."
            )
        if self._recorded_outcome() == FAIL and self._no_incident():
            self._say_next(
                "The feature FAIL recorded for this deploy still stands, with no incident: run",
                f"{self._cmd('--tag', self.tag, '--no-feature', *self._this_deploy())}, and do what its NEXT lines say.",
            )

    def _open_incident(self, failing: list[Result], part: str) -> None:
        record = self.record
        for _, incident in self.state_dir.incidents():
            if (
                incident.get("record") == record.get("id")
                and incident.get("state") == "stopped"
            ):
                self._say_next(
                    f"incident {incident['id']} for this deploy is stopped: no new incident, no clock, no rollback.",
                    "Report this failure and push; the owner decides what happens next.",
                )
                return
            if incident.get("record") == record.get("id") and incident.get("state") in (
                "armed",
                "alerting",
                "discussing",
            ):
                self._say_next(
                    f"incident {incident['id']} is already open for this deploy: the session that opened it follows its NEXT lines",
                    f"({self._cmd('--incident', incident['id'], 'show')}).",
                    "Any other session, or one that never saw those lines: report this failure and push, then run",
                    f"`{self._cmd('--incident', incident['id'], 'stopped')}`. A new session never wakes it.",
                )
                return
        deployed = record.get("deployed") or {}
        target = record.get("serving") or {}
        safe, reasons = self._safe_now(part)
        now = self.clock.time()
        state = "armed" if safe else "alerting"
        incident_id = f"{_stamp(now)}-{secrets.token_hex(2)}"
        incident = {
            "schema": 1,
            "id": incident_id,
            "app": self.app.name,
            "environment": self.env_name,
            "tag": self.tag,
            "record": record.get("id"),
            "new_revision": deployed.get("revision"),
            "new_digest": deployed.get("digest"),
            "target_tag": target.get("tag"),
            "target_revision": target.get("revision"),
            "failing": [r.id for r in failing],
            "part": part,
            "opened_at": _iso(now),
            "deadline": now + DISCUSSION_WINDOW,  # then, not safe alone, every hour
            "session": self.args.session or secrets.token_hex(4),
            "state": state,
            "safe_alone": safe,
            "reasons": reasons,
            "command": (record.get("rollback") or {}).get("command"),
            "drill": bool(self.args.drill_fail),
            "history": [{"at": _iso(now), "event": "opened", "state": state}],
        }
        self.state_dir.ensure()
        self.opened = incident
        self._save(
            self.state_dir.incident_path(incident_id),
            incident,
            exclusive=True,
        )
        self._print_procedure(incident, failing)

    def _safe_now(self, part: str) -> tuple[bool, list[str]]:
        record = self.record
        new_revision = (record.get("deployed") or {}).get("revision")
        safe, reasons = safe_alone(
            self,
            self.app.rollback,
            self.env_name,
            serving=self._recorded_target(record),
            new_tag=record.get("tag"),
            new_revision=new_revision,
            part=part,
            record=record,
        )
        deployed = record.get("deployed") or {}
        if self.env.serving is not None and not (
            new_revision and deployed.get("digest")
        ):
            missing = "the record has no deployed revision and digest (--deployed wasn't run?)"
            safe, reasons = False, [*reasons, missing]
        if running := self._running_reasons():
            safe, reasons = False, [*reasons, *running]
        if new_revision and any(
            r.get("app") == self.app.name
            # One abandoned since counts: its deploy may have run all the same.
            and new_revision
            in [(r.get(at) or {}).get("revision") for at in ("serving", "deployed")]
            and str(r.get("created_at")) > str(record.get("created_at"))
            for _, r in self.state_dir.records(self.env_name)
        ):
            again = f"a later deploy was recorded while {new_revision} served"
            safe, reasons = False, [*reasons, again]
        return safe, reasons

    def _running_reasons(self) -> list[str]:
        """Not safe alone while any scenario of this app and environment, deployment or
        forced, may still be running."""
        running = [
            str(r.get("id"))
            for _, r in self._feature_records()
            if _in_flight(r.get("feature"))
        ]
        if not running:
            return []
        return [f"a billable scenario may still be running ({', '.join(running)})"]

    def _print_procedure(self, incident: dict, failing: list[Result]) -> None:
        say = self._say_next
        path = self.state_dir.incident_path(incident["id"])
        where = "STAGING DRILL" if incident.get("drill") else "PRODUCTION"
        deadline, reasons = incident["deadline"], incident["reasons"]
        commits = (self.record or {}).get("commits")
        impacts = sorted({r.impact for r in failing if r.impact})
        if incident.get("part") == "feature":
            say(
                "1. A feature failure isn't re-run (it costs money): its classification is the confirmation."
            )
        say(
            f"2. Incident {incident['id']} is open ({incident['state']}): {self.state_dir.show(path)}",
            "3. Report at once. Write to the owner in this session, these REPORT lines, starting with the first:",
        )
        self._say(
            "REPORT",
            f"{where} SMOKE FAILED: {self.app.name} {self.tag} (incident {incident['id']})",
            *(f"failing ({r.part}): {r.id}: {r.detail}" for r in failing),
            *(f"users likely see: {impact}" for impact in impacts),
            f"rollback command: {incident.get('command') or 'none declared'}",
            *(
                ["it would undo: unknown"]
                if commits is None
                else [f"it would undo {len(commits)} commit(s):"]
                + [f"  {line}" for line in commits]
            ),
            *_safe_lines(incident["safe_alone"], reasons),
            f"Rolling back at {_hhmm(deadline)} unless you reply before then. Any reply stops this."
            if incident["safe_alone"]
            else f"Not safe to roll back without you: {'; '.join(reasons) or 'uncertain'}. I won't act. I'll alert again at {_hhmm(deadline)}.",
        )
        say(
            "   If this session has a push notification tool, send the first REPORT line and the time with it."
        )
        wake = self._cmd(
            "--incident", incident["id"], "wake", "--session", incident["session"]
        )
        discussing = self._cmd("--incident", incident["id"], "discussing")
        if incident["safe_alone"]:
            say(
                f"4. Start the clock: a background command `sleep {DISCUSSION_WINDOW}`, and end the turn.",
                "5. Any message in this session before the deadline, from the owner or relayed by a coordinating session,",
                f"   is a discussion: stop the clock, run `{discussing}`,",
                "   and roll nothing back. From then on nothing rolls back by itself; the owner decides.",
                "6. When the clock fires, or this session wakes for any reason, and no message has arrived since the report,",
                f"   run `{wake}` first and do exactly what it prints.",
                "   If this session was resumed, restarted or compacted since the report, don't run the wake command:",
                f"   run `{self._cmd('--incident', incident['id'], 'stopped')}` and report.",
                f"   It acts only while the incident is armed, from {_hhmm(deadline)} to {_hhmm(deadline + WAKE_WINDOW)}, "
                "for this session's token;",
                "   otherwise it reports and sets the incident stopped. If a message has arrived, run `discussing` instead.",
                "7. Before any rollback it re-checks what serves (the incident's revision and digest), that no deploy run",
                "   is queued or in progress, and the app's own conditions.",
                "8. Then it prints the rollback, its smoke and what to report. Never a second rollback.",
            )
        else:
            say(
                f"4. Not safe alone: never act. Start the clock: a background command `sleep {DISCUSSION_WINDOW}`, and end the turn.",
                f"9. When it fires, run `{wake}`: it says to push the alert again",
                "   and restart the clock for 60 minutes. Repeat until the owner replies; any reply: run",
                f"   `{discussing}`. The owner decides.",
            )
            self._say_ordered(incident)
        say("10. Never act on exit 3 or exit 2.")

    def _incident(self, incident_id: str, event: str) -> int:
        if not re.fullmatch(r"[0-9TZ]+-[0-9a-f]{4}", incident_id):
            raise KitError("an incident id looks like 20261221T101500Z-ab12")
        path = self.state_dir.incident_path(incident_id)
        say = self._say_next
        with self.state_dir.run_lock(self.app.name, self.env_name):
            incident = _read_json(path)
            if not incident:
                raise KitError(
                    f"no incident {incident_id} ({self.state_dir.show(path)})"
                )
            here = (self.app.name, self.env_name)
            if (incident.get("app"), incident.get("environment")) != here:
                raise KitError(
                    f"incident {incident_id} is for another app or environment"
                )
            state = incident.get("state")
            if event == "show":
                say(
                    f"incident {incident_id}: {state}; deadline {_hhmm(incident.get('deadline', 0))}; failing {', '.join(incident.get('failing') or [])}",
                    f"rollback command: {incident.get('command') or 'none'}; safe alone: {'yes' if incident.get('safe_alone') else 'no'}",
                )
            elif event == "discussing" and state in ("armed", "alerting"):
                self._set_incident(path, incident, "discussing", "a message arrived")
                say(
                    "discussing: stop the clock. Nothing rolls back by itself now; the owner decides."
                )
                self._say_ordered(incident)
            elif event == "discussing":
                say(f"incident {incident_id} is {state}: nothing changes")
                if state == "discussing":
                    self._say_ordered(incident)
            elif event == "stopped":
                if state not in ("rolled-back", "stopped"):
                    self._set_incident(path, incident, "stopped", "set by the session")
                now = "rolled-back already" if state == "rolled-back" else "stopped"
                say(
                    f"incident {incident_id} is {now}: report it and push. Nothing more happens by itself."
                )
            elif event == "rolling-back":
                if state == "rolling-back":
                    self._rollback_steps(incident, started=True)
                    return 0
                if state not in ("alerting", "discussing"):
                    raise KitError(
                        f"incident {incident_id} is {state}: the owner orders a rollback from "
                        "alerting or discussing"
                    )
                self._must_still_serve(incident)
                # Saved before the command is shown: a lost session never runs it twice.
                self._set_incident(path, incident, "rolling-back", "the owner's order")
                self._rollback_steps(incident)
            elif event == "rolled-back":
                ordered = state in ("alerting", "discussing")  # nobody else's to start
                if not ordered and state not in ("rolling-back", "rolled-back"):
                    raise KitError(
                        f"incident {incident_id} is {state}, not rolling-back (nor alerting or "
                        "discussing, where a person may order the rollback)"
                    )
                if state != "rolled-back":  # a repeat only prints the report again
                    self._must_be_restored(incident)
                    why = "the rollback and its smoke passed"
                    if ordered:  # run by hand, without `rolling-back` first
                        order = "a person's rollback"
                        self._set_incident(path, incident, "rolling-back", order)
                    self._set_incident(path, incident, "rolled-back", why)
                say(
                    f"report: ROLLED BACK: {self.app.name} {self.env_name} from {incident.get('tag')} "
                    f"to {incident.get('target_tag') or incident.get('target_revision')}, with the smoke's RESULT lines; push."
                )
            elif event == "wake":
                return self._wake(path, incident)
            else:
                raise KitError(
                    "an incident event is show, discussing, wake, rolling-back, rolled-back or stopped"
                )
            return 0

    def _must_still_serve(self, incident: dict) -> None:
        """An ordered rollback starts only while the incident's revision serves (where the
        environment says what serves): after another deploy it would undo that one."""
        if self.env.serving is None:
            return
        now, mine = (
            getattr(self._serving(), "revision", None),
            incident.get("new_revision"),
        )
        if now and mine in (None, now):
            return
        what = f"{now} serves, not {mine}" if now else "what serves couldn't be read"
        raise KitError(
            f"{what}: the incident is unchanged, and nothing is rolled back. Report it to the owner"
        )

    def _must_be_restored(self, incident: dict) -> None:
        """`rolled-back` is recorded only once the rollback's target is seen serving (where
        the environment says what serves). Uncertain is a refusal: nothing is changed."""
        if self.env.serving is None:
            return
        serving = self._serving()
        revision = getattr(serving, "revision", None)
        tag = getattr(serving, "tag", None)
        if self.app.rollback and self.app.rollback.target == "revision":
            target = incident.get("target_revision")
            restored = bool(target) and revision == target
        else:
            target = incident.get("target_tag")
            restored = (bool(target) and tag == target) and revision != incident.get(
                "new_revision"
            )
        if restored:
            return
        what = (
            f"{revision} ({tag or 'unknown tag'}) serves"
            if revision
            else "what serves couldn't be read"
        )
        stopped = self._cmd("--incident", incident["id"], "stopped")
        raise KitError(
            f"{what}, and the rollback's target is {_safe_word(target, 120)}: the incident is unchanged\n"
            f"If the target isn't restored, run `{stopped}` and report it; never a second rollback"
        )

    def _expect_restored(self, incident: dict) -> tuple[list[str], list[str]]:
        """(--expect-revision for the smoke of the restored release, a line when only the
        rollback's own run can name its revision). None where the flag would be refused."""
        if self.env.serving is None or any(
            c.id == REVISION_CHECK for c in self.app.checks
        ):
            return [], []
        if self.app.rollback and self.app.rollback.target == "revision":
            target = incident.get("target_revision")
            return (["--expect-revision", target] if target else []), []
        if isinstance(self.env.serving, VersionEndpoint):
            return [], []
        return [], [
            "    Add --expect-revision with the revision that command's deploy made, if its run names one."
        ]

    def _say_ordered(self, incident: dict) -> None:
        """What the owner's order starts, for an incident no clock acts on."""
        self._say_next(
            "If the owner orders the rollback, and only then (never on your own, whatever a clock says):",
            f"   run `{self._cmd('--incident', incident['id'], 'rolling-back')}`. It records that the rollback started,",
            "   and prints the command to run and the steps after it.",
        )

    def _rollback_steps(self, incident: dict, *, started=False) -> None:
        """Steps 8.1 to 8.4: the rollback, its smoke, and what records it. `started`: its
        command may have run already, so it isn't given again."""
        say, incident_id = self._say_next, incident["id"]
        target = incident.get("target_tag") or "<target tag>"
        expected, by_hand = self._expect_restored(incident)
        if started:
            say(
                f"incident {incident_id} is rolling-back already, so its command may have run: never run it a second time.",
                "    See whether it finished, and go on from there:",
            )
        else:
            say(
                "8.1 The incident is rolling-back. Run the rollback command now, and wait for it to finish:"
            )
            self._emit(
                "COMMAND",
                incident.get("command") or "none declared: the owner says how",
            )
        say(
            f"8.2 Then run: {self._cmd('--tag', target, '--no-feature', *expected)}",
            *by_hand,
            "    If it exits 3 because slauth didn't answer, wait 5 minutes and run it once more: that isn't",
            "    the restored release failing. Its second result is the one that counts below.",
            "8.3 The command finished and that smoke didn't fail (exit 0, or exit 3 with only the feature",
            f"    not run): run `{self._cmd('--incident', incident_id, 'rolled-back')}`. It checks that",
            f"    the target serves. Only then report `ROLLED BACK: {self.app.name} {self.env_name} from {incident.get('tag')} to {target}`",
            "    with the smoke's RESULT lines, and push.",
            "8.4 The command failed, that smoke failed or couldn't run, or 8.3 was refused: report it, push, and run",
            f"    `{self._cmd('--incident', incident_id, 'stopped')}`. Never a second rollback.",
        )

    def _wake(self, path: Path, incident: dict) -> int:
        say = self._say_next
        now = self.clock.time()
        state = incident.get("state")
        incident_id = incident["id"]
        same = bool(self.args.session) and self.args.session == incident.get("session")
        deadline = float(incident.get("deadline") or 0)

        def stop(why: str) -> int:
            self._set_incident(path, incident, "stopped", why)
            say(
                f"STOPPED ({why}). Never roll back now: report it to the owner, push, and end."
            )
            self._emit(
                "REPORT",
                f"{self.app.name} {self.env_name} incident {incident_id}: stopped ({why}); nothing was rolled back",
            )
            return 0

        if state == "alerting" and not same:
            say("a different session: report only, and act on nothing")
            return 0
        if state == "alerting":
            incident["deadline"] = now + ALERT_EVERY
            self._set_incident(path, incident, "alerting", "alerted again")
            self._emit(
                "REPORT",
                f"STILL FAILING, not safe to roll back without you: {self.app.name} {incident.get('tag')} (incident {incident_id}). "
                f"I'll alert again at {_hhmm(now + ALERT_EVERY)}.",
            )
            say(
                f"push that line, start the clock again (`sleep {ALERT_EVERY}`), and end the turn. Never act."
            )
            return 0
        if state != "armed":
            say(f"incident {incident_id} is {state}: nothing to do beyond reporting")
            return 0
        if not same:
            return stop(
                "a different session, or no --session: only the session that opened it acts"
            )
        if now < deadline:
            say(
                f"not yet: the deadline is {_hhmm(deadline)}. Start the clock for the time left (`sleep {int(deadline - now) + 1}`)."
            )
            return 0
        if now > deadline + WAKE_WINDOW:
            return stop(
                f"woke after {_hhmm(deadline + WAKE_WINDOW)}, more than 5 minutes after the deadline"
            )
        if _rolled_back(incident):
            return stop("this incident already rolled back once")
        record_path = self.state_dir.record_path(incident.get("record"))
        record = _read_json(record_path)
        if not record:
            return stop("its deployment record is gone")
        serving = self._serving()
        new_digest = incident.get("new_digest")
        if not (new_digest and serving and serving.digest):
            return stop("a digest is missing (in the record, or as it serves)")
        if (
            serving.revision != incident.get("new_revision")
            or serving.digest != new_digest
        ):
            return stop("what serves isn't the incident's revision and digest any more")
        rollback = self.app.rollback
        runs = (
            rollback.deploy_runs.active(self, self.env_name)
            if rollback and rollback.deploy_runs
            else None
        )
        if runs is None:
            return stop(
                f"the active deploy runs couldn't be read or told apart ({_RUN_NAME_FIX})"
            )
        if runs:
            return stop("a deploy run is queued or in progress")
        self.record_path, self.record = record_path, record
        safe, reasons = self._safe_now(incident.get("part") or "fast")
        if not safe:
            return stop("not safe alone on the re-check: " + "; ".join(reasons))
        if not deadline <= self.clock.time() <= deadline + WAKE_WINDOW:
            return stop(
                f"the checks ended after {_hhmm(deadline + WAKE_WINDOW)}, more than 5 minutes after the deadline"
            )
        why = "the clock ran out with no message"
        self._set_incident(path, incident, "rolling-back", why)
        self._rollback_steps(incident)
        return 0


def _safe_lines(safe: bool, reasons) -> list[str]:
    return [f"safe alone: {'yes' if safe else 'no'}", *(f"  - {r}" for r in reasons)]


def _in_flight_note(record: dict) -> str:
    """Which record holds a scenario in flight, and how a person clears it."""
    return (
        f"{_safe_word(record.get('id'), 120)} holds a feature `{record['feature']['state']}` "
        "and unreconciled (reconcile it, then "
        + _reconciled_command(record.get("tag"), record["feature"], record.get("id"))
        + ")"
    )


def _reconciled_command(tag, state: dict, record_id) -> str:
    """The acknowledgement of one scenario, by its name (or its record's id)."""
    scenario = state.get("name") or record_id
    return (
        "--feature-reconciled"
        + (f" --tag {_safe_word(tag)}" if tag else "")
        + f" --scenario {_safe_word(scenario, 120)}"
    )


def _live(slauth: Slauth) -> list:
    """A client's flows whose refresh token may still be live."""
    return [t for t in slauth.flows if t.live]


def _closed_at(incident: dict) -> float | None:
    """When the incident first reached `rolled-back` or `stopped`, or None while open."""
    for entry in incident.get("history") or []:
        if entry.get("state") in ("rolled-back", "stopped"):
            return _parse_time(entry.get("at"))
    return None


def _rolled_back(incident: dict) -> bool:
    """The incident reached `rolling-back` once: never a second rollback."""
    return any(h.get("state") == "rolling-back" for h in incident.get("history") or [])


def _in_flight(state) -> bool:
    """A feature state whose billable call may have been made and isn't reconciled."""
    return isinstance(state, dict) and state.get("state") in ("submitting", "submitted")


def _local_hosts(app) -> list[str]:
    """The hosts the app's `local` environment declares (its base, issuer and hosts)."""
    env = app.envs.get("local")
    urls = (env.url, env.issuer, *env.hosts) if env else ()
    return [host_of(url) for url in urls]


def _flatten(value: dict, prefix: str = "") -> dict:
    flat = {}
    for key, item in value.items():
        name = f"{prefix}{key}"
        if isinstance(item, dict):
            flat.update(_flatten(item, name + "."))
        else:
            flat[name] = item
    return flat


def _redact_tree(value, redactor: Redactor, limit: int | None = 300):
    if isinstance(value, dict):
        return {k: _redact_tree(v, redactor, limit) for k, v in value.items()}
    if isinstance(value, list):
        return [_redact_tree(v, redactor, limit) for v in value]
    if isinstance(value, str):
        return redactor(value, limit)
    return value


def _verdict(results: list[Result]) -> str:
    required = [r for r in results if r.required]
    if any(r.status == FAIL for r in required):
        return V_FAIL
    if any(r.status == NOTRUN for r in required):
        return V_NOT_A_PASS
    return V_PASS


def _part_verdict(status: str | None) -> str | None:
    return {PASS: V_PASS, FAIL: V_FAIL, NOTRUN: V_NOT_A_PASS}.get(status, status)


def _counts(results: list[Result]) -> str:
    def n(status):
        return sum(1 for r in results if r.status == status)

    text = f"{n(PASS)} passed, {n(FAIL)} failed, {n(NOTRUN)} not run, {n(WARN)} warning{'s' if n(WARN) != 1 else ''}"
    return text + (f", {n(SKIP)} skipped" if n(SKIP) else "")


def _checkout_root(runner) -> Path:
    here = Path(sys.argv[0] or ".").resolve().parent
    result = runner(["git", "rev-parse", "--show-toplevel"], cwd=str(here), timeout=30)
    if result.code != 0 or not result.stdout.strip():
        raise KitError("the smoke runs from a git checkout of the app")
    return Path(result.stdout.strip())


def _main_checkout(runner, root: Path) -> Path:
    result = runner(
        ["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
        cwd=str(root),
        timeout=30,
    )
    if result.code != 0 or not result.stdout.strip():
        raise KitError(
            "the main checkout couldn't be found (git rev-parse --git-common-dir)"
        )
    return Path(result.stdout.strip()).parent


# --- the pin ------------------------------------------------------------------------------

KIT_FILES = ("slsmoke.py", "slsmoke_fakes.py")


def _pin_main(argv) -> int:
    """`pin-check`: the pin's kit version and each file's sha256 match (lint runs it).
    `pin-update`: rewrite the hashes (slauth, after a kit change)."""
    here = Path(__file__).resolve().parent
    pin = here / "slsmoke.pin"
    hashes = {
        name: hashlib.sha256((here / name).read_bytes()).hexdigest()
        for name in KIT_FILES
    }
    if argv[:1] == ["pin-update"]:
        try:
            current = tomllib.loads(pin.read_text())
        except (OSError, tomllib.TOMLDecodeError):
            current = {}
        lines = [
            "# The smoke kit: scripts/slsmoke.py and scripts/slsmoke_fakes.py, vendored byte-identical from",
            "# stridelabs-ai/slauth (docs/smoke-convention.md). Lint runs `python3 scripts/slsmoke.py pin-check`,",
            "# which fails when either file changes without this pin. An app copies both files from slauth at one",
            '# commit and writes that commit\'s full sha as `commit`; in slauth itself it is "origin"',
            "# (accepted only by slauth's own `pin-check --origin`).",
            f'kit = "{KIT_VERSION}"',
            f'source = "{current.get("source", "stridelabs-ai/slauth")}"',
            f'commit = "{current.get("commit", "origin")}"',
            "",
            "[sha256]",
            *[f'"{name}" = "{digest}"' for name, digest in hashes.items()],
            "",
        ]
        pin.write_text("\n".join(lines))
        print(f"slsmoke.pin: updated ({', '.join(KIT_FILES)})")
        return 0
    if argv[:1] != ["pin-check"] or argv[1:] not in ([], ["--origin"]):
        print("usage: slsmoke.py pin-check [--origin] | pin-update", file=sys.stderr)
        return 2
    origin = argv[1:] == ["--origin"]  # slauth's own lint and CI, where the kit is made
    try:
        data = tomllib.loads(pin.read_text())
    except (OSError, tomllib.TOMLDecodeError):
        print("slsmoke.pin: FAIL: missing or not TOML", file=sys.stderr)
        return 1
    problems = []
    if data.get("kit") != KIT_VERSION:
        problems.append(
            f"the pin's kit {data.get('kit')!r} isn't slsmoke.py's {KIT_VERSION!r}"
        )
    commit = str(data.get("commit", ""))
    if commit == "origin" and not origin:
        problems.append(
            'commit is "origin", which only slauth\'s own check accepts (pin-check --origin): '
            "an app's copy names the slauth commit it was copied from (40 hex)"
        )
    elif commit != "origin" and not re.fullmatch(r"[0-9a-f]{40}", commit):
        problems.append(
            "commit is the slauth commit the kit was copied from (40 hex), or origin in slauth"
        )
    pinned = data.get("sha256") or {}
    for name, digest in hashes.items():
        if pinned.get(name) != digest:
            problems.append(
                f"{name} changed without the pin (sha256 {digest[:12]}..., pinned {str(pinned.get(name))[:12]}...)"
            )
    if set(pinned) - set(KIT_FILES):
        problems.append("the pin names a file that isn't part of the kit")
    if problems:
        for problem in problems:
            print(f"slsmoke.pin: FAIL: {problem}", file=sys.stderr)
        print(
            "A kit change is made in stridelabs-ai/slauth and re-vendored, never edited in place.",
            file=sys.stderr,
        )
        return 1
    print(f"slsmoke.pin: OK (kit {KIT_VERSION}, {len(hashes)} files)")
    return 0


if __name__ == "__main__":
    raise SystemExit(_pin_main(sys.argv[1:]))
