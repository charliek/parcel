#!/usr/bin/env python3
"""parcel's post-deploy smoke (docs/smoke-convention.md in stridelabs-ai/slauth), on the
vendored kit (`scripts/slsmoke.py`, pinned by `scripts/slsmoke.pin`; never edit either).

    scripts/smoke.py <local|production> [--tag <release tag>] ...   (--help for the rest)

Tiers: build, health, anon, signin (session shape: parcel's own `/auth/login` with its
client `parcel`; the command line's shape: `parcel-cli` on a loopback redirect, its token
at `/api/v1/me`, revoked at the end), mcp (the connector `parcel-claude-code`), pat
(parcel's own `pcl_` API token, the credential field `token`), write, logs. The web
sign-in runs before `mcp`, which refuses an identity that has never signed in on the web.

`signin.cli` and its two controls (that token is refused at `/mcp`, and a connector's at
the API) start with the first release that takes a command line's token: a smoke of an
older one, after a rollback, leaves them out. The kit has no tier for a command line, so
they are `signin` checks. That release's smoke counts only if its report lists
`signin.cli`.

No feature tier: parcel's core job, publishing a page and serving it from the sandboxed
content origin, is the `write` tier, and nothing in parcel is billable.

The write tier also shows that page as another app's frame would (`/embed/...`), when the
page's own policy names another app (`PARCEL_EMBED_ORIGINS`): so on neither a server
without the setting nor, after a rollback, a release from before it.

Writes: one private one-file page titled `smoke-<run id>` (no slug), published with the
web session, fetched from the content origin, given a second version, fetched again,
deleted and confirmed gone (the API answers 404 and the old content URL stops serving).
If the publish commits but its answer fails or is lost, the cleanup finds the page by that
exact title and deletes it.
Before writing, the run deletes at most five of its user's own `smoke-*` pages older than
15 minutes (left by a cancelled run). What stays: the page's at most two
content-addressed blobs, until parcel's GC collects blobs that are unreferenced and past
their grace period (crates/parcel-server/src/gc.rs).

Limits: parcel has no per-user rate limiter; the smoke user is an ordinary user under the
ordinary upload limits (file, version and quota sizes, concurrent uploads).

Local profile (`local`): the owner's stack under prox, the app at
https://parcel.local.stridelabs.ai (Vite, which proxies /api, /auth/ and /mcp), the content
origin at https://parcelcontent.local.stridelabs.ai, and the backend directly at
https://parcelapi.local.stridelabs.ai, where `/version` and `/health/ready` are reached
because Vite doesn't forward them. It leaves out build.digest and logs.errors (no Cloud
Run), health.spa (the Vite dev server serves no built `/assets/`), the two controls of
signin.cli (they need `/mcp`), and anon.mcp and the whole mcp tier: parcel's MCP server needs an https app origin without a port and
.env.example leaves it off locally, so the mcp tier is proved against the kit's fakes
(scripts/smoke_test.py) and first runs for real in production. For a stack not under prox,
these override the local profile only (read from the environment, `local` only):
  PARCEL_SMOKE_ISSUER          slauth's issuer (default https://auth.local.stridelabs.ai)
  PARCEL_SMOKE_CONTENT_URL     the content origin
  PARCEL_SMOKE_BACKEND_URL     where /version and /health/ready answer; with --url and
                               without this, the --url base (a bare backend serves all
                               but `/`: sign-in ends there, and it 404s unless
                               PARCEL_STATIC_DIR=frontend/dist after `cd frontend && bun run build`)
  PARCEL_SMOKE_SLAUTH_COOKIE   slauth's session cookie name (default slauth_session_local)

Containment if the smoke user is compromised: parcel has no admin route or CLI that
disables a user, so this step is the owner's. After disabling the user at slauth, end its
sessions and refuse its tokens in parcel's production (Neon) database:
  UPDATE users SET disabled_at = now(), session_epoch = session_epoch + 1
   WHERE email = '<smoke email>';
which ends its 7-day web session and refuses every `pcl_` token it holds and every
access token a provider gave it (crates/parcel-server/src/auth/mod.rs). Then replace the user, and delete what it made.

Rollback: the ROLLBACK declaration below, and the "Rollback" section of deploy/README.md.
"""

import datetime
import json
import os
import re
import secrets
import urllib.parse

import slsmoke

PROJECT = "projects-413401"
REGION = "us-central1"
REGISTRY = f"{REGION}-docker.pkg.dev/{PROJECT}/stridelabs/parcel"

# Must be no later than the first release that contains this smoke and /version, and no
# release between ADOPTED and that one may lack them: each such release FAILs build.version.
# A later ADOPTED skips build.version and the gated checks on that first release. Date tags
# are cut from main by /deploy:build, so a release cut after this merges contains it; the
# owner checks this before the first deploy.
ADOPTED = "v2026.12.21"

CLIENT = "parcel"  # parcel's first-party web client at slauth
CONNECTOR = "parcel-claude-code"  # its registry connector (loopback redirect)
CLI_CLIENT = "parcel-cli"  # its command line's own public client (loopback redirect)
# What `parcel login` asks for (config.rs, DEFAULT_CLI_SCOPES), and the `aud` that
# AUTH_SLAUTH_CLI_AUDIENCE demands of it.
CLI_SCOPE = "openid offline_access email profile parcel:read parcel:write"
CLI_AUDIENCE = "parcel"
# The first release that takes a command line's token. A guess, as ADOPTED was: if that
# release's tag turns out earlier than this, these checks are silently left out, so its
# report is read for `signin.cli`.
CLI_SINCE = "v2026.12.26"
# The app that shows production's parcels in a frame (deploy/env.production), and the
# first release that lets it. A guess as well: set to that release's tag before its smoke
# runs, and its report is read for a passing `anon.embed` (deploy/README.md, "CI and
# deploys"). Too late a tag here leaves `anon.embed` out, and only `write.page` can
# say so (NOTRUN): in production, when that check runs, gets to its end, and the page's
# policy names another app. So only a passing `anon.embed` in the report is sure.
FALCONER = "https://falconer.stridelabs.ai"
EMBED_SINCE = "v2026.12.27"
MCP_SCOPE = "openid parcel:read"  # whoami needs only read; no offline_access
# `__Host-` on an https origin, plain on http (crates/parcel-server/src/auth/cookie.rs).
SESSION_COOKIES = ("__Host-parcel_session", "parcel_session")
SWEEP_AGE = 15 * 60  # parcel has no feature, so its longest run is the 15-minute margin
SWEEP_MAX = 5
TOKENS_PAGE = "parcel's /tokens page"  # where a person revokes a `pcl_` token
JSON_ACCEPT = {"Accept": "application/json"}
HTML_ACCEPT = {"Accept": "text/html"}
NO_PARCEL = "a" * 12  # well formed, and nobody's: ids are random
# What a browser sends for a frame's navigation from another host of the same site; the
# framing app's `Referer` goes with it (`framed_by`).
FRAME = {
    **HTML_ACCEPT,
    "Sec-Fetch-Site": "same-site",
    "Sec-Fetch-Mode": "navigate",
    "Sec-Fetch-Dest": "iframe",
}
# What tower-http's ServeDir sends for a built asset (mime_guess 2.0.5: text/javascript for
# .js, text/css for .css); application/javascript is the older name for the first.
ASSET_TYPES = {
    ".js": ("text/javascript", "application/javascript"),
    ".css": ("text/css",),
}
MCP_HEADERS = {
    "Accept": "application/json, text/event-stream",
    "MCP-Protocol-Version": "2025-06-18",
}
MCP_INITIALIZE = {
    "jsonrpc": "2.0",
    "id": 1,
    "method": "initialize",
    "params": {
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": {"name": "slsmoke", "version": slsmoke.KIT_VERSION},
    },
}

LOCAL_URL = "https://parcel.local.stridelabs.ai"
LOCAL_BACKEND = "https://parcelapi.local.stridelabs.ai"
BACKEND_VAR = "PARCEL_SMOKE_BACKEND_URL"


def local_env(environ) -> slsmoke.Env:
    """The local profile, with the overrides the header lists. `hosts` is (the content
    origin, the backend)."""

    def pick(name: str, default: str) -> str:
        return (environ.get(name) or default).rstrip("/")

    return slsmoke.Env(
        url=LOCAL_URL,
        issuer=pick("PARCEL_SMOKE_ISSUER", "https://auth.local.stridelabs.ai"),
        hosts=(
            pick(
                "PARCEL_SMOKE_CONTENT_URL", "https://parcelcontent.local.stridelabs.ai"
            ),
            pick(BACKEND_VAR, LOCAL_BACKEND),
        ),
        cookie=environ.get("PARCEL_SMOKE_SLAUTH_COOKIE") or "slauth_session_local",
    )


PRODUCTION = slsmoke.Env(
    url="https://parcel.stridelabs.ai",
    issuer="https://auth.stridelabs.ai",
    hosts=("https://parcelcontent.stridelabs.ai",),  # the content origin
    serving=slsmoke.CloudRun(
        "parcel", region=REGION, project=PROJECT, package=REGISTRY
    ),
)

# The rollback is a traffic move back to the previous revision. That revision boots
# without a ledger check (RUN_MIGRATIONS=false, deploy/cloud-run-service.yaml), so a newer
# schema doesn't stop it; a redeploy of an older tag is never the rollback (its migrate
# job refuses a newer ledger). The post-rollback smoke's build.digest is the read-back of
# `status.traffic`: one revision at 100%, the target's image. It can name that image only
# when the target release was built with `provenance: false` (release.yml): an older one is
# an image index, which the kit never calls safe to roll back to alone. parcel is also not
# safe alone until `rehearsed["production"]` has a date; until then a production FAIL means
# alert (the kit says so). The kit tells parcel's deploy runs apart by deploy.yml's
# `run-name`, and counts a title naming no environment as uncertain.
ROLLBACK = slsmoke.Rollback(
    command=(
        f"gcloud run services update-traffic parcel --region {REGION} --project {PROJECT} "
        "--to-revisions={target}=100"
    ),
    target="revision",
    migrations=("crates/parcel-server/migrations",),
    blockers=(),
    floors=(),
    undoes_feature=True,
    rehearsed={"production": None},  # a date once the rollback has been rehearsed there
    deploy_runs=slsmoke.GitHubRuns("deploy.yml", repo="charliek/parcel"),
)


# --- shared steps -------------------------------------------------------------------------


def content_origin(run) -> str:
    """The sandboxed content origin: the environment's first host."""
    return run.env.hosts[0]


def backend(run) -> str:
    """Where `/version` and `/health/ready` answer: the app's base when deployed; locally
    the backend directly (Vite doesn't forward them), or the --url base when it is given
    without PARCEL_SMOKE_BACKEND_URL."""
    if run.env_name == "local" and (run.environ.get(BACKEND_VAR) or not run.args.url):
        return run.env.hosts[1]
    return run.url


def same_email(value, run) -> bool:
    return (
        isinstance(value, str)
        and value.strip().lower() == str(run.credential["email"]).strip().lower()
    )


def session_cookie(run):
    """(name, value) of parcel's session cookie in the app origin's jar, or None."""
    for name in SESSION_COOKIES:
        value = run.http.cookie(name, run.url)
        if value:
            return name, value
    return None


def sign_out(run) -> None:
    """parcel's own sign-out, everywhere (it bumps the user's session epoch, so the
    session this run made can't be replayed), then the control: the old cookie is
    refused. Its `redirect` may be slauth's logout URL and is never followed; the kit
    signs out of slauth itself, last."""
    held = session_cookie(run)
    if held is None:
        run.pass_("no parcel session to end")
        return
    name, value = held
    answer = run.call(
        "POST", "/auth/logout?everywhere=true", body=b"", headers=JSON_ACCEPT
    )
    body = run.expect(answer, 200, what="POST /auth/logout").obj("POST /auth/logout")
    if not isinstance(body.get("redirect"), str):
        run.fail("POST /auth/logout: the answer names no redirect")
    old = run.bind(f"{name}={value}", run.url)
    after = run.call("GET", "/api/v1/me", headers={"Cookie": old, **JSON_ACCEPT})
    run.expect(after, 401, what="GET /api/v1/me (the ended session)")
    run.pass_("signed out of parcel everywhere; the old session cookie is refused")


def sign_in_web(run) -> None:
    """The session shape: parcel's own login through slauth's silent grant to its
    callback, with parcel's authorize request checked exactly, then GET /api/v1/me with
    the cookie for the credential's identity. Registers parcel's sign-out first, so it
    runs after every later cleanup that needs the session."""
    run.on_cleanup("cleanup.session", lambda: sign_out(run))
    # The provider named, so a second configured provider can't turn this into a chooser.
    walk = run.slauth.follow_app_login(run.url + "/auth/login?provider=slauth")
    asked = walk["asked"]
    expected = {
        "client_id": CLIENT,
        "redirect_uri": run.url + "/auth/callback",
        # The environment's API resource as slauth registers it (apps.yaml): the declared
        # origin's, not --url's, since a bare local stack still names parcel's local API
        # (slauth registers https resources only). parcel would sign in without it
        # (it is optional there), so it is checked here.
        "resource": run.env.url + "/api",
    }
    for field, value in expected.items():
        if asked.get(field) != value:
            how = "asks for another" if field in asked else "sends no"
            run.fail(f"parcel's authorize request {how} {field}")
    if "audience" in asked:
        run.fail("parcel's authorize request sends audience (only RFC 8707 resource)")
    if "openid" not in asked.get("scope", "").split():
        run.fail("parcel's authorize request's scope lacks openid")
    if session_cookie(run) is None:
        run.fail("parcel's sign-in set no session cookie")
    answer = run.call("GET", "/api/v1/me", headers=JSON_ACCEPT)
    body = run.expect(answer, 200, what="GET /api/v1/me (session)")
    if not same_email(body.obj("GET /api/v1/me").get("email"), run):
        run.fail("GET /api/v1/me (session) answered for another identity")


def with_token_alone(run) -> dict:
    """Headers for a request answered on its bearer token alone: a cookie of our own in
    place of the jar's, which holds the web session by now, so that a server that fell
    back to the session couldn't pass for one that took the token."""
    return {"Cookie": run.bind("parcel_session=none", run.url), **JSON_ACCEPT}


def connector_tokens(run):
    """The connector's tokens, authorized once a run (the signin tier's control and the
    mcp tier both use them)."""
    if "mcp_tokens" not in run.state:
        run.state["mcp_tokens"] = run.slauth.authorize_connector(
            CONNECTOR, run.url + "/mcp", MCP_SCOPE, app="parcel"
        )
    return run.state["mcp_tokens"]


def me_with_token(run, value: str):
    """GET /api/v1/me with a `pcl_` token, bound to parcel's origin only."""
    return run.call(
        "GET", "/api/v1/me", bearer=run.bind(value, run.url), headers=JSON_ACCEPT
    )


def token_valid(run, value: str) -> bool:
    answer = me_with_token(run, value)
    body = answer.json() if answer.status == 200 else None
    return isinstance(body, dict) and same_email(body.get("email"), run)


def revoke_token(run, token_id: str) -> None:
    path = "/api/v1/tokens/" + urllib.parse.quote(token_id, safe="")
    run.expect(run.call("DELETE", path), 204, what="DELETE /api/v1/tokens/{id}")


def setup(run):
    """--setup: the first web sign-in (so parcel has the user's row, with the same exact
    checks as signin.session), then a `pcl_` token minted with that session, unless the
    one on file still answers for the smoke user. A token that can't be written is
    revoked. A replaced token is revoked by hand on parcel's own Tokens page."""
    sign_in_web(run)
    held = run.credential.get("token")
    if held and token_valid(run, held):
        run.pass_("the parcel token on file is still valid; nothing minted")
        return
    answer = run.call(
        "POST", "/api/v1/tokens", json={"name": "smoke"}, headers=JSON_ACCEPT
    )
    created = run.expect(answer, 201, what="POST /api/v1/tokens").obj(
        "POST /api/v1/tokens"
    )
    value = created.get("secret")
    if isinstance(value, str) and value:
        run.bind(value, run.url)  # a secret from here on, before anything else
    token_id = (created.get("token") or {}).get("id")
    if not (isinstance(value, str) and value.startswith("pcl_")) or not isinstance(
        token_id, str
    ):
        run.fail("POST /api/v1/tokens: the answer has no token and id")
    grant = f'the parcel API token "smoke" (id {token_id})'
    # Proved before it is written, so the file never holds a token that can't sign in.
    try:
        proved = token_valid(run, value)
    except BaseException:
        # The proof itself failed (a network error, an unexpected answer, Ctrl-C): the
        # minted token is still live, so revoke it before the failure goes on.
        try:
            revoke_token(run, token_id)
        except slsmoke.Outcome:
            run.fail(
                "the token just minted couldn't be proved against GET /api/v1/me, "
                f"and revoking it failed: revoke {grant} by hand on {TOKENS_PAGE}; "
                "nothing written"
            )
        raise
    if not proved:
        try:
            revoke_token(run, token_id)
        except slsmoke.Outcome:
            run.fail(
                "the token just minted doesn't answer GET /api/v1/me for the smoke user, "
                f"and revoking it failed: revoke {grant} by hand on {TOKENS_PAGE}; "
                "nothing written"
            )
        run.fail(
            "the token just minted doesn't answer GET /api/v1/me for the smoke user: "
            "revoked; nothing written"
        )
    run.save_credential(
        {"token": value},
        revoke=lambda: revoke_token(run, token_id),
        # Named if the revocation fails too, with parcel's page, not the kit's default
        # (slauth's).
        grant=grant,
        where=TOKENS_PAGE,
    )
    run.pass_("a parcel API token minted and written (token)")


APP = slsmoke.App(
    "parcel",
    envs={"local": local_env(os.environ), "production": PRODUCTION},
    adopted=ADOPTED,
    # `token`, not `pat`: the kit's `run.pat` binds a PAT to slauth's origin too and
    # `run.pat_refused` asks slauth, and a `pcl_` token is parcel's, never slauth's. The
    # kit registers a field named `token` with the redactor when it loads the credential.
    fields={"pat": ["token"]},
    rollback=ROLLBACK,
    setup=setup,
    impact={
        "signin": "users or `parcel login` can't sign in, or a token works where it mustn't",
        "write": "users can't publish or update pages in parcel, or their pages don't serve",
        "pat": "older CLIs' and scripts' API tokens stop working",
    },
    # Never a content path: a content URL's path holds a capability (content/token.rs).
    routes=(
        "/version",
        "/health/ready",
        "/health/live",
        "/assets/{file}",
        "/auth/login",
        "/auth/callback",
        "/auth/logout",
        "/tokens",
        "/api/v1/me",
        "/api/v1/tokens",
        "/api/v1/tokens/{id}",
        "/api/v1/parcels",
        "/api/v1/parcels/{id}",
        "/api/v1/parcels/{id}/view",
        "/api/v1/parcels/{id}/versions",
        "/mcp",
        "/.well-known/oauth-protected-resource/mcp",
    ),
)


# --- build, health, anon -----------------------------------------------------------------


@APP.check("build.version", tier="build", since=ADOPTED)
def build_version(run):
    run.check_version(base=backend(run))


@APP.check("build.digest", tier="build", profiles=("production",))
def build_digest(run):
    run.check_digest()


@APP.check("health.ready", tier="health")
def health_ready(run):
    answer = run.call("GET", backend(run) + "/health/ready", headers=JSON_ACCEPT)
    body = run.expect(answer, 200, what="GET /health/ready").obj("GET /health/ready")
    if body.get("status") != "ok":
        run.fail("GET /health/ready: 200, but its status isn't ok")
    run.pass_("ok: the database answers")


@APP.check("health.content", tier="health")
def health_content(run):
    answer = run.call("GET", content_origin(run) + "/health/live")
    run.expect(answer, 200, what="GET /health/live (content origin)")
    if answer.body.strip() != b"ok":
        run.fail("GET /health/live (content origin): 200, but not ok")
    run.pass_("the content origin answers")


@APP.check("health.spa", tier="health", profiles=("production",))
def health_spa(run):
    answer = run.call("GET", "/", headers=HTML_ACCEPT)
    run.expect(answer, 200, what="GET /")
    if not answer.header("Content-Type").startswith("text/html"):
        run.fail("GET /: 200, but not text/html")
    found = re.search(
        rb'(?:src|href)="(/assets/[A-Za-z0-9._-]+\.(?:js|css))"', answer.body
    )
    if not found:
        run.fail("GET /: the page references no /assets/ script or stylesheet")
    path = found.group(1).decode()
    asset = run.call("GET", path)
    run.expect(asset, 200, what="GET /assets/{file}")
    # A missing file is index.html, 200 (spa.rs's fallback for client-side routes), so
    # the status alone can't tell the asset from the app shell.
    kind = asset.header("Content-Type").split(";")[0].strip().lower()
    wanted = ASSET_TYPES[path[path.rindex(".") :]]
    if kind == "text/html":
        run.fail(
            "GET /assets/{file}: 200, but the SPA's index.html (the asset is missing)"
        )
    if kind not in wanted:
        run.fail(f"GET /assets/{{file}}: 200, but not {wanted[0]}")
    run.pass_("the SPA's entry and one of its assets")


@APP.check("anon.me", tier="anon")
def anon_me(run):
    answer = run.call("GET", "/api/v1/me", headers=JSON_ACCEPT)
    run.expect(answer, 401, what="GET /api/v1/me (no credential)")
    run.pass_("401 without a credential")


@APP.check("anon.mcp", tier="anon", profiles=("production",))
def anon_mcp(run):
    # No credential and no Origin, as an MCP client sends.
    answer = run.call(
        "POST", "/mcp", json=MCP_INITIALIZE, headers=MCP_HEADERS, origin=False
    )
    run.expect(answer, 401, what="POST /mcp (no credential)")
    metadata = f'resource_metadata="{run.url}/.well-known/oauth-protected-resource/mcp"'
    if metadata not in answer.header("WWW-Authenticate"):
        run.fail("POST /mcp: the 401 doesn't name /mcp's resource_metadata")
    run.pass_("401 with resource_metadata")


@APP.check("anon.embed", tier="anon", profiles=("production",), since=EMBED_SINCE)
def anon_embed(run):
    """Who may frame a parcel, read off the refusal of one there isn't: exactly parcel's
    own app and Falconer, so a lost setting fails and so does an origin too many."""
    what = "GET /embed/p/{id} (no such parcel, as Falconer's frame)"
    answer = run.call("GET", f"/embed/p/{NO_PARCEL}", headers=framed_by(FALCONER))
    run.secret(answer.header("Location"))
    run.expect(answer, 404, what=what)
    for name in ("X-Frame-Options", "Set-Cookie", "Location"):
        if answer.header(name):
            run.fail(f"{what}: 404, but with {name}")
    only_falconer(run, policies_of(answer), what)
    run.pass_("only parcel and Falconer may show a parcel in a frame")


# --- signed in -------------------------------------------------------------------------------


@APP.check("signin.session", tier="signin")
def signin_session(run):
    sign_in_web(run)
    run.state["session"] = True
    run.pass_(
        "parcel's own sign-in (client, redirect, resource exact), then GET /api/v1/me"
    )


@APP.check("signin.cli", tier="signin", since=CLI_SINCE)
def signin_cli(run):
    """`parcel login` as slauth and the server see it. The kit revokes the refresh token
    in `cleanup.revoke`."""
    tokens = run.slauth.authorize_token(
        CLI_CLIENT,
        f"http://127.0.0.1:{53900 + secrets.randbelow(300)}/callback",
        run.env.url + "/api",  # the declared origin's, as in sign_in_web
        CLI_SCOPE,
        audience=CLI_AUDIENCE,
    )
    if not {"parcel:read", "parcel:write"} <= tokens.scope:
        run.fail("parcel-cli's token lacks parcel:read or parcel:write")
    answer = run.call(
        "GET", "/api/v1/me", bearer=tokens.access, headers=with_token_alone(run)
    )
    body = run.expect(answer, 200, what="GET /api/v1/me (command-line token)")
    if not same_email(body.obj("GET /api/v1/me").get("email"), run):
        run.fail("GET /api/v1/me: the command-line token answers for another identity")
    run.state["cli_tokens"] = tokens  # for the control: only a token the API takes
    run.pass_("signed in as parcel-cli, then GET /api/v1/me with its token")


@APP.check(
    "signin.control.cli-mcp", tier="signin", profiles=("production",), since=CLI_SINCE
)
def signin_control_cli_mcp(run):
    tokens = run.get("cli_tokens")
    answer = run.call(
        "POST",
        run.url + "/mcp",
        bearer=tokens.access,
        json=MCP_INITIALIZE,
        headers=MCP_HEADERS,
        origin=False,
    )
    run.expect(answer, 401, what="POST /mcp (the command line's token)")
    run.pass_("the command line's token is refused at /mcp")


@APP.check(
    "signin.control.connector-api",
    tier="signin",
    profiles=("production",),
    since=CLI_SINCE,
)
def signin_control_connector_api(run):
    tokens = connector_tokens(run)
    answer = run.call(
        "GET", "/api/v1/me", bearer=tokens.access, headers=with_token_alone(run)
    )
    run.expect(answer, 401, what="GET /api/v1/me (the connector's token)")
    run.pass_("the connector's token is refused at the API")


@APP.check("mcp.whoami", tier="mcp", profiles=("production",))
def mcp_whoami(run):
    tokens = connector_tokens(run)
    client = run.mcp(run.url + "/mcp", tokens.access)
    client.initialize()
    if "whoami" not in client.tools_list():
        run.fail("MCP tools/list has no whoami")
    who = client.structured(client.call("whoami"))
    if not same_email(who.get("email"), run):
        run.fail("MCP whoami answered for another identity")
    run.pass_("initialize, tools/list, whoami: the smoke user")


@APP.check("mcp.control.id-token", tier="mcp", profiles=("production",))
def mcp_control_id_token(run):
    tokens = run.get("mcp_tokens")
    if tokens.id_token is None:
        run.notrun("the connector flow returned no ID token to try")
    answer = run.call(
        "POST",
        run.url + "/mcp",
        bearer=tokens.id_token,
        json=MCP_INITIALIZE,
        headers=MCP_HEADERS,
        origin=False,
    )
    run.expect(answer, 401, what="POST /mcp (an ID token)")
    run.pass_("the connector's ID token is refused at /mcp")


@APP.check("pat.me", tier="pat")
def pat_me(run):
    value = run.credential["token"]
    answer = me_with_token(run, value)
    if answer.status == 401:
        token_refused(run, value, answer)
    body = run.expect(answer, 200, what="GET /api/v1/me (parcel token)")
    if not same_email(body.obj("GET /api/v1/me").get("email"), run):
        run.fail("GET /api/v1/me: the parcel token answers for another identity")
    run.pass_("GET /api/v1/me with the parcel token")


def token_refused(run, value: str, answer) -> None:
    """parcel refused the token: FAIL if it still lists it as active and doesn't say it
    is paused, else NOTRUN ("token not usable"), in the style of the kit's
    `run.pat_refused`. The list exposes each token's non-secret display prefix (`pcl_` +
    8), which identifies it without its value."""
    listed = run.call("GET", "/api/v1/tokens", headers=JSON_ACCEPT)
    body = listed.json() if listed.status == 200 else None
    tokens = body.get("tokens") if isinstance(body, dict) else None
    if not isinstance(tokens, list):
        run.notrun(
            "GET /api/v1/me refused the parcel token, and GET /api/v1/tokens couldn't say "
            "whether it is active",
            code="pat",
        )
    active = any(isinstance(t, dict) and t.get("prefix") == value[:12] for t in tokens)
    # A token unused by a web sign-in for 30 days is paused (auth/mod.rs): the 401 says so.
    paused = "paused" in error_message(answer)
    if active and not paused:
        run.fail("GET /api/v1/me: parcel refused a token it still lists as active")
    why = "says it is paused" if active else "no longer lists it (revoked or expired)"
    run.notrun(
        f"token not usable: GET /api/v1/me refused it, and parcel {why}: re-run --setup",
        code="pat",
    )


def error_message(answer) -> str:
    """parcel's error body's message (`{"error": {"message", "type"}}`): read to classify
    a refusal, never printed."""
    body = answer.json()
    error = body.get("error") if isinstance(body, dict) else None
    return str(error.get("message", "")) if isinstance(error, dict) else ""


# --- write --------------------------------------------------------------------------------


def multipart(metadata: dict, files: dict) -> dict:
    """A publish upload (publish.rs): one `metadata` JSON part, one `file` part per file
    whose filename is the published path."""
    boundary = "slsmoke-" + secrets.token_hex(12)
    chunks = [
        f'--{boundary}\r\nContent-Disposition: form-data; name="metadata"\r\n'
        "Content-Type: application/json\r\n\r\n".encode(),
        json.dumps(metadata).encode(),
        b"\r\n",
    ]
    for path, data in files.items():
        chunks += [
            f'--{boundary}\r\nContent-Disposition: form-data; name="file"; '
            f'filename="{path}"\r\nContent-Type: text/html\r\n\r\n'.encode(),
            data,
            b"\r\n",
        ]
    chunks.append(f"--{boundary}--\r\n".encode())
    return {
        "body": b"".join(chunks),
        "headers": {
            "Content-Type": f"multipart/form-data; boundary={boundary}",
            **JSON_ACCEPT,
        },
    }


def page(name: str, marker: str) -> dict:
    html = (
        f'<!doctype html><html><head><meta charset="utf-8"><title>{name}</title></head>'
        f"<body><p>{marker}</p></body></html>"
    )
    return {"index.html": html.encode()}


def parcel_path(parcel_id: str, rest: str = "") -> str:
    return "/api/v1/parcels/" + urllib.parse.quote(parcel_id, safe="") + rest


def created_at(item: dict):
    """`created_at` as a Unix time, or None when it isn't an RFC 3339 time with an offset
    (a naive time would be read as this machine's local time)."""
    try:
        stamp = datetime.datetime.fromisoformat(str(item.get("created_at")))
    except ValueError:
        return None
    return None if stamp.utcoffset() is None else stamp.timestamp()


def own_pages(run) -> list:
    """The user's own pages (GET /api/v1/parcels, scope mine by default), each with an id."""
    answer = run.call("GET", "/api/v1/parcels?limit=200", headers=JSON_ACCEPT)
    listed = run.expect(answer, 200, what="GET /api/v1/parcels").obj(
        "GET /api/v1/parcels"
    )
    items = listed.get("parcels")
    if not isinstance(items, list):
        run.fail("GET /api/v1/parcels: no parcels list")
    return [i for i in items if isinstance(i, dict) and isinstance(i.get("id"), str)]


def sweep(run) -> int:
    """At most five of the user's own `smoke-*` pages older than the longest run."""
    now = run.clock.time()
    old = [
        item["id"]
        for item in own_pages(run)
        if str(item.get("title", "")).startswith("smoke-")
        and (created_at(item) or now) < now - SWEEP_AGE
    ][:SWEEP_MAX]
    for parcel_id in old:
        gone = run.call("DELETE", parcel_path(parcel_id))
        run.expect(gone, 204, 404, what="DELETE /api/v1/parcels/{id} (a leftover)")
    return len(old)


def view(run, parcel_id: str, version: int, marker: str) -> tuple:
    """The owner-scope content URL the web viewer gets (`.../view`), whose page passed
    `served`. The URL is a capability: kept out of every output, and returned, with the
    page's policies, for the deleted-page control and the frame."""
    answer = run.call(
        "GET", parcel_path(parcel_id, f"/view?version={version}"), headers=JSON_ACCEPT
    )
    grant = run.expect(answer, 200, what="GET /api/v1/parcels/{id}/view").obj(
        "GET /api/v1/parcels/{id}/view"
    )
    url = grant.get("content_url")
    if not isinstance(url, str) or not url:
        run.fail("GET /api/v1/parcels/{id}/view: no content_url")
    return url, served(run, url, f"version {version}", marker)


def served(run, url: str, what: str, marker: str) -> str:
    """GET a content URL (a secret from here on): on the content origin, holding `marker`,
    with the sandbox CSP. Returns the page's policies."""
    run.secret(url)
    run.secret(urllib.parse.urlsplit(url).path)
    if slsmoke.origin_of(url) != slsmoke.origin_of(content_origin(run)):
        run.fail(f"{what}: the content URL isn't on the content origin")
    answer = run.call("GET", url, headers=HTML_ACCEPT)
    run.expect(answer, 200, what=f"GET the page's {what} (content origin)")
    if marker.encode() not in answer.body:
        run.fail(f"the content origin serves another page than {what}")
    policies = policies_of(answer)
    if not sandboxed(policies):
        run.fail("the content origin serves the page without the sandbox CSP")
    return policies


def policies_of(answer) -> str:
    """Every Content-Security-Policy header of an answer, joined by commas."""
    headers = answer.headers
    return ", ".join(
        (headers.get_all("Content-Security-Policy") or ())
        if headers is not None
        else ()
    )


def directives(header: str) -> list:
    """A Content-Security-Policy value (every such header, joined by commas) parsed as CSP3
    parses a serialized policy list, one dict of names to values per policy: policies split
    on `,`, directives on `;`, a directive's name is its first ASCII-whitespace-separated
    token lowercased and only a name's first occurrence in a policy counts."""
    policies = []
    for policy in header.split(","):
        found = {}
        for directive in policy.split(";"):
            tokens = re.split(r"[\t\n\f\r ]+", directive.strip("\t\n\f\r "))
            if tokens[0]:
                found.setdefault(tokens[0].lower(), tokens[1:])
        policies.append(found)
    return policies


def sandboxed(header: str) -> bool:
    """Whether these policies sandbox the page without `allow-same-origin` (compared
    lowercased): at least one must have a `sandbox` directive, and none may let the page
    keep its origin."""
    found = [p["sandbox"] for p in directives(header) if "sandbox" in p]
    return bool(found) and not any(
        "allow-same-origin" in (value.lower() for value in values) for values in found
    )


def ancestors(header: str) -> list:
    """The `frame-ancestors` values of an answer with one policy; [] for any other."""
    policies = directives(header)
    return policies[0].get("frame-ancestors", []) if len(policies) == 1 else []


def embeds(run) -> bool:
    """Whether Falconer must be able to show this release's parcels. It comes from the
    environment and the tag, never from what the release answers: a content origin that
    forgot Falconer would otherwise excuse itself from being tried."""
    if run.env_name != "production":
        return False
    return slsmoke.parse_tag(run.tag) >= slsmoke.parse_tag(EMBED_SINCE)


def only_falconer(run, policies: str, what: str) -> None:
    """Fails unless `policies` let exactly parcel's own app and Falconer frame `what`."""
    if ancestors(policies) != [slsmoke.origin_of(run.url), FALCONER]:
        run.fail(f"{what}: frame-ancestors isn't exactly parcel's app and Falconer")


def framed_by(origin: str) -> dict:
    """The headers of the frame an app at `origin` shows a parcel in."""
    return {**FRAME, "Referer": origin + "/"}


def framed(run, parcel_id: str, marker: str, app: str, policies: str) -> None:
    """The page in the frame of the app at `app`: the embed address sends the smoke user's
    session on to the content origin, which serves it under the same `policies` as in
    parcel's own viewer. Two controls: without the app's `Referer` it doesn't, and the same
    four headers get nothing at an API route."""
    what = "GET /embed/p/{id}"
    path = "/embed/p/" + urllib.parse.quote(parcel_id, safe="")
    headers = framed_by(app)
    answer = run.call("GET", path, headers=headers)
    url = answer.header("Location")
    if url:
        run.secret(url)
    run.expect(answer, 302, what=f"{what} (as a named app's frame)")
    shown = "version in a named app's frame"
    if served(run, url, shown, marker) != policies:
        run.fail(f"the page's {shown} has another content policy than in the viewer")
    stranger = {k: v for k, v in headers.items() if k != "Referer"}
    refused = run.call("GET", path, headers=stranger)
    run.secret(refused.header("Location"))
    run.expect(refused, 404, what=f"{what} (no Referer)")
    if refused.header("Location"):
        run.fail(f"{what}: a Location without the named app's Referer")
    me = run.call("GET", "/api/v1/me", headers={**headers, **JSON_ACCEPT})
    run.expect(me, 401, what="GET /api/v1/me (the session, in a named app's frame)")


def delete_page(run, parcel_id: str, *statuses) -> None:
    """DELETE the page, answered with one of `statuses`, then confirm the API 404s it."""
    gone = run.call("DELETE", parcel_path(parcel_id))
    run.expect(gone, *statuses, what="DELETE /api/v1/parcels/{id}")
    after = run.call("GET", parcel_path(parcel_id), headers=JSON_ACCEPT)
    run.expect(after, 404, what="GET /api/v1/parcels/{id} (deleted)")


@APP.check("write.page", tier="write")
def write_page(run):
    run.get("session")  # NOTRUN when the web sign-in didn't pass
    swept = sweep(run)
    name = f"smoke-{run.run_id}"
    markers = [f"slsmoke {run.run_id} version {n}" for n in (1, 2)]
    parcel_id = None  # known once the publish answers with it
    deleted = False

    def cleanup():  # runs while still signed in, after a failure too
        if deleted:
            run.pass_("nothing left: the page was deleted and confirmed gone")
            return
        # A publish can commit and still not answer with its id (a 500 after the row
        # exists, a lost answer): then the page is found by this run's exact title.
        ids = (
            [parcel_id]
            if parcel_id
            else [item["id"] for item in own_pages(run) if item.get("title") == name]
        )
        if not ids:
            run.pass_("nothing was published")
            return
        for each in ids:
            delete_page(run, each, 204, 404)
        run.pass_("the page is gone")

    # Before the publish, so a page it made is cleaned up whatever its answer was.
    run.on_cleanup("cleanup.page", cleanup)
    upload = multipart({"title": name}, page(name, markers[0]))
    answer = run.call("POST", "/api/v1/parcels", **upload)
    created = run.expect(answer, 201, what="POST /api/v1/parcels").obj(
        "POST /api/v1/parcels"
    )
    found = (created.get("parcel") or {}).get("id")
    if not isinstance(found, str) or not re.fullmatch(r"[A-Za-z0-9_-]{1,64}", found):
        run.fail("POST /api/v1/parcels: the answer names no parcel id")
    parcel_id = found
    first, _ = view(run, parcel_id, 1, markers[0])
    upload = multipart({}, page(name, markers[1]))
    answer = run.call("POST", parcel_path(parcel_id, "/versions"), **upload)
    added = run.expect(answer, 201, what="POST /api/v1/parcels/{id}/versions").obj(
        "POST /api/v1/parcels/{id}/versions"
    )
    if (added.get("version") or {}).get("version") != 2:
        run.fail("POST /api/v1/parcels/{id}/versions: the new version isn't 2")
    _, policies = view(run, parcel_id, 2, markers[1])
    own = {slsmoke.origin_of(url) for url in (run.url, run.env.url)}
    if embeds(run):
        only_falconer(run, policies, "the page on the content origin")
    others = [app for app in ancestors(policies) if app not in own]
    if others:
        framed(run, parcel_id, markers[1], others[0], policies)
    delete_page(run, parcel_id, 204)
    stale = run.call("GET", first, headers=HTML_ACCEPT)
    run.expect(stale, 403, 404, 410, what="GET the deleted page (content origin)")
    deleted = True  # only once its absence is confirmed
    if others and run.env_name == "production" and not embeds(run):
        # The release is fine and the smoke isn't: loud, but no reason to roll back.
        run.notrun(
            f"another app may frame parcels, but {run.tag} is before EMBED_SINCE "
            f"({EMBED_SINCE}), so anon.embed was left out: correct EMBED_SINCE in "
            "scripts/smoke.py and run this again"
        )
    run.pass_(
        f"published, served sandboxed, updated, served again, "
        f"{'shown in another app, ' if others else ''}deleted and gone "
        f"({swept} leftover(s) swept)"
    )


@APP.check("logs.errors", tier="logs", profiles=("production",))
def logs_errors(run):
    run.check_error_logs()


if __name__ == "__main__":
    APP.main()
