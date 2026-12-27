"""Tests for scripts/smoke.py: the real smoke, driven through the kit's `run_cli` against
the kit's fake issuer (`slsmoke_fakes.FakeSlauth`) and a parcel-shaped fake app below, on
loopback only. Run from the repo root: `python3 -m unittest scripts/smoke_test.py`.

Each case runs in a throwaway git repository (the kit's `.smoke/` state and
`smoke-users.toml` live in its main checkout), so nothing lands in a real tree. The
`production` and `local` environments are swapped for ones pointing at the fakes; the
rest of the run is the real smoke's (its checks, profiles, fields and routes).
"""

import email.parser
import email.policy
import io
import json
import os
import re
import secrets
import stat
import subprocess
import sys
import tempfile
import types
import unittest
import urllib.parse
import urllib.request
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import slsmoke
import smoke
from slsmoke_fakes import (
    FakeClock,
    FakeRunner,
    FakeServer,
    FakeSlauth,
    Reply,
    _s256,
)

TAG = "v2026.12.27"
BEFORE_EMBED = "v2026.12.26"  # a release that lets no other app frame a parcel
BEFORE_CLI = "v2026.12.25"  # a release that takes no command-line token
EMAIL = "smoke+parcel@example.test"
PASSWORD = "pw-" + secrets.token_urlsafe(12)
REVISION = "parcel-00011-abc"
DIGEST = "sha256:" + "a" * 64
SANDBOX = "sandbox allow-scripts allow-forms allow-popups"
_DIRECT = urllib.request.build_opener(urllib.request.ProxyHandler({}))


class FakeParcel(FakeServer):
    """parcel's surface, as the smoke reaches it: `/version`, `/health/ready`, the SPA and
    one asset, `/auth/login` -> slauth -> `/auth/callback` (a `parcel_session` cookie),
    `/auth/logout`, `/api/v1/me`, `/api/v1/tokens`, `/api/v1/parcels` (multipart publish,
    list, get, delete, versions, view) and `/mcp`; `content` is the second origin that
    serves a view's capability URL. Knobs: `version`, `ready`, `login` (overrides of the
    authorize query, None drops one), `session_other`, `anon_open`, `refuse_pcl`,
    `pause_pcl`, `logout_noop`, `mcp_other`, `mcp_is_error`, `mcp_no_metadata`,
    `mcp_takes_id_token`, `refuse_cli`, `cli_other`, `mcp_takes_cli`,
    `api_takes_connector`, `cookie_beats_bearer`, `fail_publish`, `publish_then_500`, `fail_update`, `no_csp`,
    `csp`, `embed_csp`, `framers`, `embed_header`, `embed_takes_anyone`, `embed_shows_another`,
    `frame_session_everywhere`,
    `delete_noop`, `on_mint`, `refuse_minted`, `fail_token_list`, `spa_asset`."""

    def __init__(self, slauth: FakeSlauth, clock: FakeClock):
        super().__init__(host="localhost")  # 127.0.0.1 redirects are slauth-screened
        self.slauth = slauth
        self.clock = clock
        self.content = FakeServer(host="127.0.0.1")
        self.version = TAG
        self.ready = 200
        self.login: dict = {}
        # The API resource parcel sends: its own origin's unless set (a bare local stack
        # sends the local profile's, the one slauth registers).
        self.resource: str | None = None
        self.session_other = False
        self.anon_open = False
        self.refuse_pcl = False
        self.pause_pcl = False
        self.logout_noop = False
        self.mcp_other = False
        self.mcp_is_error = False
        self.mcp_no_metadata = False
        self.mcp_takes_id_token = False
        self.refuse_cli = False  # the API answers 401 to a command line's token
        self.cli_other = False
        self.mcp_takes_cli = False
        self.api_takes_connector = False
        self.cookie_beats_bearer = False  # a session answers for any bearer token
        self.fail_publish = False
        self.publish_then_500 = False  # the row committed, then the answer failed
        self.fail_update = False
        self.no_csp = False
        self.csp: str | None = None  # the content CSP's value, when not parcel's own
        self.embed_csp: str | None = None  # `csp`, for a link the embed address gave
        self.embedded: set = set()  # the tokens of those links
        self.framers: list = [smoke.FALCONER]  # PARCEL_EMBED_ORIGINS
        self.embed_header: tuple | None = None  # one more on the embed address's refusals
        self.embed_takes_anyone = False  # no Referer needed
        self.embed_shows_another = False  # a link to some other page
        self.frame_session_everywhere = False  # the frame rule on every route
        self.delete_noop = False
        self.on_mint = None
        self.throttle_token_delete = False
        self.refuse_minted = False  # a token POST /api/v1/tokens mints answers 401
        self.fail_token_list = False
        # The asset the SPA's index references; the built ones are in `assets`.
        self.spa_asset = "/assets/index-abc123.js"
        self.assets = {"index-abc123.js": "text/javascript"}
        self.pending: dict = {}
        self.sessions: dict = {}  # cookie value -> (email, epoch)
        self.epochs: dict = {}
        self.logouts: list = []
        self.ended_cookie_answers: list = []
        self.tokens: dict = {}  # secret -> {id, email, name, revoked}
        self.parcels: dict = {}
        self.grants: dict = {}  # content token -> (parcel id, version)
        self.capabilities: list = []  # every content URL path handed out
        self._routes()
        self._content_routes()

    def start(self):
        self.content.start()
        return super().start()

    def stop(self) -> None:
        self.content.stop()
        super().stop()

    # Helpers a test uses.

    def mint(self, email: str, name: str = "smoke") -> tuple[str, str]:
        value = "pcl_" + secrets.token_hex(16)
        token_id = secrets.token_hex(8)
        self.tokens[value] = {
            "id": token_id,
            "email": email,
            "name": name,
            "revoked": False,
        }
        self.slauth.issued.append(value)
        return token_id, value

    def seed(self, title: str, age: float, naive: bool = False) -> str:
        parcel_id = secrets.token_hex(6)
        self.parcels[parcel_id] = {
            "title": title,
            "email": EMAIL,
            "created": self.clock.time() - age,
            "versions": [b"<p>old</p>"],
            "deleted": False,
            "naive": naive,  # its created_at sent without a UTC offset
        }
        return parcel_id

    def live_parcels(self) -> list:
        return [k for k, v in self.parcels.items() if not v["deleted"]]

    # Who is asking.

    def _session(self, request):
        value = request.cookie("parcel_session")
        elsewhere = request.header("sec-fetch-site") not in ("", "same-origin", "none")
        if elsewhere and not (
            request.path.startswith("/embed/") or self.frame_session_everywhere
        ):
            return None
        entry = self.sessions.get(value or "")
        if entry is None or entry[1] != self.epochs.get(entry[0], 0):
            return None
        return entry[0]

    def _who(self, request):
        """(email, refusal): parcel's order: any Authorization header is the bearer path
        (a `pcl_` token, then a command line's access token), else the session cookie."""
        if self.cookie_beats_bearer and self._session(request):
            return self._session(request), None
        if request.header("authorization"):
            claims = self.slauth.token_claims(request.bearer)
            if claims is not None:
                return self._api_access(claims)
            entry = self.tokens.get(request.bearer or "")
            if (
                entry is None
                or entry["revoked"]
                or entry.get("refused")
                or self.refuse_pcl
            ):
                return None, "invalid, revoked or expired token"
            if self.pause_pcl:
                return None, "this token is paused: sign in to Parcel on the web"
            return entry["email"], None
        email = self._session(request)
        if email and self.session_other:
            email = "someone-else@example.test"
        return email, "sign in or pass a bearer token"

    def _api_access(self, claims):
        """auth/bearer.rs, as far as the smoke reaches it: an `at+jwt` for the API's
        audience, issued to the command line's client, with `parcel:read`."""
        taken = (
            claims["_header"].get("typ") == "at+jwt"
            and "parcel" in (claims.get("aud") or [])
            and claims.get("client_id") == "parcel-cli"
            and "parcel:read" in str(claims.get("scope", "")).split()
            and not self.refuse_cli
        ) or (
            self.api_takes_connector and claims.get("client_id") == smoke.CONNECTOR
        )
        if not taken:
            return None, "this access token is not accepted"
        if self.cli_other:
            return "someone-else@example.test", None
        return (self.slauth.user_by_id(claims["sub"]) or {}).get("email"), None

    def _auth(self, request, *, unsafe=False):
        email, why = self._who(request)
        if email is None:
            return None, _error(401, why, "Unauthorized")
        if unsafe and not request.bearer and request.header("origin") != self.url:
            return None, _error(403, "cross-origin", "Forbidden")
        return email, None

    def _summary(self, parcel_id: str) -> dict:
        p = self.parcels[parcel_id]
        stamp = slsmoke._iso(p["created"])  # an RFC 3339 time, as parcel sends
        if p.get("naive"):
            stamp = stamp.removesuffix("Z")
        return {
            "id": parcel_id,
            "title": p["title"],
            "current_version": len(p["versions"]),
            "created_at": stamp,
            "updated_at": stamp,
        }

    def _owned(self, parcel_id: str, email: str):
        p = self.parcels.get(parcel_id)
        if p is None or p["deleted"] or p["email"] != email:
            return None
        return p

    @staticmethod
    def _upload(request) -> tuple[dict, dict]:
        head = f"Content-Type: {request.header('content-type')}\r\n\r\n".encode()
        message = email.parser.BytesParser(policy=email.policy.HTTP).parsebytes(
            head + request.body
        )
        meta, files = {}, {}
        for part in message.iter_parts():
            name = part.get_param("name", header="content-disposition")
            data = part.get_payload(decode=True) or b""
            if name == "metadata":
                meta = json.loads(data or b"{}")
            elif name == "file":
                files[part.get_filename()] = data
        return meta, files

    # The app origin.

    def _routes(self) -> None:
        @self.route("GET", r"/version")
        def version(request):
            return Reply.json(
                200, {"name": "parcel", "version": self.version, "commit": "0" * 40}
            )

        @self.route("GET", r"/health/ready")
        def ready(request):
            status = "ok" if self.ready == 200 else "unavailable"
            return Reply.json(self.ready, {"status": status, "blob_backend": "memory"})

        index = '<!doctype html><script type="module" src="{}"></script>'

        @self.route("GET", r"/")
        def spa(request):
            return Reply.text(200, index.format(self.spa_asset))

        @self.route("GET", r"/assets/(.+)")
        def asset(request, name):
            # spa.rs: a path that isn't a built file is index.html, 200.
            if name not in self.assets:
                return Reply.text(200, index.format(self.spa_asset))
            return Reply.text(200, "export {}", self.assets[name])

        @self.route("GET", r"/auth/login")
        def login(request):
            if request.arg("provider") != "slauth":
                return Reply.redirect("/signin")
            verifier, state = secrets.token_urlsafe(32), secrets.token_urlsafe(16)
            query = {
                "response_type": "code",
                "client_id": "parcel",
                "redirect_uri": self.url + "/auth/callback",
                "scope": "openid email profile",
                "state": state,
                "nonce": secrets.token_urlsafe(8),
                "code_challenge": _s256(verifier),
                "code_challenge_method": "S256",
                "resource": self.resource or self.url + "/api",
            }
            for key, value in self.login.items():
                if value is None:
                    query.pop(key, None)
                else:
                    query[key] = value.replace("{app}", self.url)
            self.pending[state] = (verifier, query["client_id"], query["redirect_uri"])
            return Reply(
                303,
                b"",
                [
                    (
                        "Location",
                        self.slauth.url
                        + "/oauth2/auth?"
                        + urllib.parse.urlencode(query),
                    )
                ],
            )

        @self.route("GET", r"/auth/(callback|callback2)")
        def callback(request, _):
            pending = self.pending.pop(request.arg("state", ""), None)
            if pending is None or not request.arg("code"):
                return Reply.redirect("/signin?error=expired")
            verifier, client_id, redirect = pending
            form = urllib.parse.urlencode(
                {
                    "grant_type": "authorization_code",
                    "code": request.arg("code"),
                    "redirect_uri": redirect,
                    "client_id": client_id,
                    "code_verifier": verifier,
                }
            ).encode()
            port = self.slauth._server.server_address[1]  # the fake's own port
            exchange = urllib.request.Request(
                f"http://127.0.0.1:{port}/oauth2/token", data=form, method="POST"
            )
            with _DIRECT.open(exchange, timeout=10) as answer:
                body = json.loads(answer.read())
            claims = self.slauth.token_claims(body.get("access_token")) or {}
            user = self.slauth.user_by_id(claims.get("sub", "")) or {}
            if not user:
                return Reply.redirect("/signin?error=failed")
            value = secrets.token_urlsafe(24)
            self.slauth.issued.append(value)
            self.sessions[value] = (user["email"], self.epochs.get(user["email"], 0))
            return Reply(
                303,
                b"",
                [
                    ("Location", "/"),
                    ("Set-Cookie", f"parcel_session={value}; Path=/; HttpOnly"),
                ],
            )

        @self.route("POST", r"/auth/logout")
        def logout(request):
            self.logouts.append(
                {
                    "everywhere": request.arg("everywhere"),
                    "origin": request.header("origin"),
                }
            )
            if request.header("origin") != self.url:
                return _error(403, "cross-origin", "Forbidden")
            email = self._session(request)
            if email and request.arg("everywhere") == "true" and not self.logout_noop:
                self.epochs[email] = self.epochs.get(email, 0) + 1
            return Reply.json(
                200,
                {"redirect": self.slauth.url + "/oauth2/sessions/logout?state=x"},
                [("Set-Cookie", "parcel_session=; Path=/; Max-Age=0")],
            )

        @self.route("GET", r"/api/v1/me")
        def me(request):
            email, refusal = self._auth(request)
            ended = (
                request.cookie("parcel_session") and not request.bearer and self.logouts
            )
            if (
                refusal is not None
                and self.anon_open
                and not request.header("authorization")
                and not request.cookie("parcel_session")
            ):
                email, refusal = "anyone@example.test", None
            if ended:
                self.ended_cookie_answers.append(401 if refusal else 200)
            if refusal is not None:
                return refusal
            return Reply.json(200, {"id": "u1", "email": email, "name": "Smoke"})

        @self.route("GET", r"/api/v1/tokens")
        def tokens(request):
            email, refusal = self._auth(request)
            if refusal:
                return refusal
            if self.fail_token_list:
                return _error(500, "internal", "Internal Server Error")
            rows = [
                {
                    "id": t["id"],
                    "name": t["name"],
                    "prefix": value[:12],
                    "created_via": "web",
                }
                for value, t in self.tokens.items()
                if t["email"] == email and not t["revoked"]
            ]
            return Reply.json(200, {"tokens": rows})

        @self.route("POST", r"/api/v1/tokens")
        def token_create(request):
            email, refusal = self._auth(request, unsafe=True)
            if refusal:
                return refusal
            token_id, value = self.mint(email, (request.json() or {}).get("name", ""))
            self.tokens[value]["refused"] = self.refuse_minted
            if self.on_mint is not None:
                self.on_mint()
            row = {
                "id": token_id,
                "name": "smoke",
                "prefix": value[:12],
                "created_via": "web",
            }
            return Reply.json(201, {"token": row, "secret": value})

        @self.route("DELETE", r"/api/v1/tokens/([^/]+)")
        def token_delete(request, token_id):
            email, refusal = self._auth(request, unsafe=True)
            if refusal:
                return refusal
            if self.throttle_token_delete:  # a 429: the kit reads it as NOTRUN
                return _error(429, "slow down", "Too Many Requests")
            for t in self.tokens.values():
                if t["id"] == token_id and t["email"] == email and not t["revoked"]:
                    t["revoked"] = True
                    return Reply(204)
            return _error(404, "token not found", "Not Found")

        @self.route("GET", r"/api/v1/parcels")
        def parcel_list(request):
            email, refusal = self._auth(request)
            if refusal:
                return refusal
            own = [
                self._summary(k)
                for k, v in self.parcels.items()
                if v["email"] == email and not v["deleted"]
            ]
            return Reply.json(200, {"parcels": own, "total": len(own)})

        @self.route("POST", r"/api/v1/parcels")
        def parcel_create(request):
            email, refusal = self._auth(request, unsafe=True)
            if refusal:
                return refusal
            if self.fail_publish:
                return _error(500, "internal", "Internal Server Error")
            meta, files = self._upload(request)
            parcel_id = secrets.token_hex(6)
            self.parcels[parcel_id] = {
                "title": meta.get("title", ""),
                "email": email,
                "created": self.clock.time(),
                "versions": [files["index.html"]],
                "deleted": False,
            }
            if self.publish_then_500:
                # parcels.rs: publish_result can fail after the row is committed.
                return _error(500, "internal", "Internal Server Error")
            return Reply.json(
                201,
                {
                    "parcel": self._summary(parcel_id),
                    "version": {"version": 1},
                    "created": True,
                },
            )

        @self.route("GET", r"/api/v1/parcels/([^/]+)")
        def parcel_get(request, parcel_id):
            email, refusal = self._auth(request)
            if refusal:
                return refusal
            if self._owned(parcel_id, email) is None:
                return _error(404, "not found", "Not Found")
            return Reply.json(200, {"parcel": self._summary(parcel_id)})

        @self.route("DELETE", r"/api/v1/parcels/([^/]+)")
        def parcel_delete(request, parcel_id):
            email, refusal = self._auth(request, unsafe=True)
            if refusal:
                return refusal
            p = self._owned(parcel_id, email)
            if p is None:
                return _error(404, "not found", "Not Found")
            if not self.delete_noop:
                p["deleted"] = True
            return Reply(204)

        @self.route("POST", r"/api/v1/parcels/([^/]+)/versions")
        def parcel_version(request, parcel_id):
            email, refusal = self._auth(request, unsafe=True)
            if refusal:
                return refusal
            p = self._owned(parcel_id, email)
            if p is None:
                return _error(404, "not found", "Not Found")
            if self.fail_update:
                return _error(500, "internal", "Internal Server Error")
            _, files = self._upload(request)
            p["versions"].append(files["index.html"])
            return Reply.json(
                201,
                {
                    "parcel": self._summary(parcel_id),
                    "version": {"version": len(p["versions"])},
                },
            )

        @self.route("GET", r"/api/v1/parcels/([^/]+)/view")
        def parcel_view(request, parcel_id):
            email, refusal = self._auth(request)
            if refusal:
                return refusal
            p = self._owned(parcel_id, email)
            if p is None:
                return _error(404, "not found", "Not Found")
            version = int(request.arg("version") or len(p["versions"]))
            if not 1 <= version <= len(p["versions"]):
                return _error(404, "not found", "Not Found")
            token = secrets.token_urlsafe(20)
            self.grants[token] = (parcel_id, version)
            path = f"/v/{token}/index.html"
            self.capabilities.append(path)
            return Reply.json(
                200, {"content_url": self.content.url + path, "is_owner": True}
            )

        @self.route("GET", r"/embed/p/([^/]+)")
        def embed(request, parcel_id):
            # http/embed.rs, as far as the smoke reaches it.
            if not self.framers:
                return _error(404, "not found", "Not Found")
            named = request.header("referer") in [f + "/" for f in self.framers]
            frame = all(request.header(k) == v for k, v in smoke.FRAME.items())
            p = self._owned(parcel_id, self._session(request) if frame else None)
            headers = [("Content-Security-Policy", self._ancestors())]
            if p is None or not (named or self.embed_takes_anyone):
                extra = [self.embed_header] if self.embed_header else []
                page = b"<p>This parcel can't be shown here."
                return Reply(404, page, headers + extra)
            token = secrets.token_urlsafe(20)
            version = 1 if self.embed_shows_another else len(p["versions"])
            self.grants[token] = (parcel_id, version)
            self.embedded.add(token)
            path = f"/v/{token}/index.html"
            self.capabilities.append(path)
            return Reply.redirect(self.content.url + path, headers)

        @self.route("POST", r"/mcp")
        def mcp(request):
            email = self._mcp_identity(request.bearer)
            if email is None:
                challenge = (
                    'Bearer error="invalid_token"'
                    if self.mcp_no_metadata
                    else f'Bearer resource_metadata="{self.url}/.well-known/oauth-protected-resource/mcp", '
                    'scope="parcel:read parcel:write"'
                )
                return Reply.json(
                    401, {"error": "unauthorized"}, [("WWW-Authenticate", challenge)]
                )
            message = request.json() or {}
            method = message.get("method", "")
            if method.startswith("notifications/"):
                return Reply(202)
            if method == "initialize":
                result = {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "parcel"},
                }
            elif method == "tools/list":
                result = {"tools": [{"name": "whoami"}, {"name": "list_parcels"}]}
            elif (
                method == "tools/call"
                and (message.get("params") or {}).get("name") == "whoami"
            ):
                who = {
                    "email": "someone-else@example.test" if self.mcp_other else email,
                    "name": "Smoke",
                    "parcel_url": self.url,
                    "scopes": ["parcel:read"],
                }
                result = {
                    "content": [{"type": "text", "text": json.dumps(who)}],
                    "structuredContent": who,
                    "isError": self.mcp_is_error,
                }
            else:
                return Reply.json(
                    200,
                    {
                        "jsonrpc": "2.0",
                        "id": message.get("id"),
                        "error": {"code": -32601},
                    },
                )
            return Reply.json(
                200, {"jsonrpc": "2.0", "id": message.get("id"), "result": result}
            )

    def _ancestors(self) -> str:
        return " ".join(["frame-ancestors", self.url, *self.framers])

    def _mcp_identity(self, bearer):
        """An access token the fake issuer minted for this app's MCP resource; with
        `mcp_takes_id_token`, any JWT it minted (an ID token too)."""
        if not bearer:
            return None
        claims = self.slauth.token_claims(bearer)
        if claims and self.mcp_takes_cli and claims.get("client_id") == "parcel-cli":
            return (self.slauth.user_by_id(claims["sub"]) or {}).get("email")
        if (
            claims
            and claims["_header"].get("typ") == "at+jwt"
            and self.url + "/mcp" in (claims.get("aud") or [])
        ):
            return (self.slauth.user_by_id(claims["sub"]) or {}).get("email")
        if self.mcp_takes_id_token and bearer in self.slauth.issued:
            sub = slsmoke.jwt_parts(bearer)[1].get("sub", "")
            return (self.slauth.user_by_id(sub) or {}).get("email")
        return None

    # The content origin.

    def _content_routes(self) -> None:
        @self.content.route("GET", r"/health/live")
        def live(request):
            return Reply.text(200, "ok", "text/plain")

        @self.content.route("GET", r"/v/([^/]+)/(.*)")
        def serve(request, token, _path):
            grant = self.grants.get(token)
            p = self.parcels.get(grant[0]) if grant else None
            if p is None or p["deleted"]:
                return Reply.text(404, "<p>Not found</p>")
            reply = Reply(
                200, p["versions"][grant[1] - 1], [("Content-Type", "text/html")]
            )
            if not self.no_csp:
                policy = self.csp or f"{SANDBOX}; {self._ancestors()}"
                if token in self.embedded and self.embed_csp:
                    policy = self.embed_csp
                reply.headers.append(("Content-Security-Policy", policy))
            return reply


def _error(status: int, message: str, kind: str) -> Reply:
    """parcel's error body: `{"error": {"message", "type"}}`."""
    return Reply.json(status, {"error": {"message": message, "type": kind}})


class Ran:
    """One run's exit code, output, per-check (status, detail) and JSON summary."""

    def __init__(self, code: int, out: str, err: str, summary: dict | None):
        self.code, self.out, self.err, self.summary = code, out, err, summary
        self.checks = {}
        for line in out.splitlines():
            found = re.match(
                r"^(PASS|FAIL|WARN|NOTRUN|SKIP)\s+(\S+?)(?::\s(.*))?$", line
            )
            if found:
                self.checks[found.group(2)] = (found.group(1), found.group(3) or "")

    def status(self, check_id: str) -> str | None:
        return self.checks.get(check_id, (None, ""))[0]

    def detail(self, check_id: str) -> str:
        return self.checks.get(check_id, (None, ""))[1]


class DeployCommandTest(unittest.TestCase):
    def test_every_step_after_record_names_the_record(self):
        command = Path(__file__).resolve().parents[1] / ".claude/commands/deploy_app.md"
        found = re.findall(r"`(scripts/smoke\.py production [^`]*)`", command.read_text())
        bound = ("--deployed", "--superseded", "--abandon", "--expect-revision")
        steps = [c for c in found if any(flag in c for flag in bound)]
        for flag in bound:
            self.assertTrue(any(flag in c for c in steps), flag)
        for step in steps:
            self.assertIn("--record-id <id>", step)


class SmokeTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name) / "repo"
        self.root.mkdir()
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        self.clock = FakeClock()
        self.runner = FakeRunner()
        self.runner.cloud_run(
            service="parcel", revision=REVISION, digest=DIGEST, tags={DIGEST: [TAG]}
        )
        self.runner.on("gcloud", "logging", "read", stdout="")
        self.slauth = FakeSlauth().start()
        self.addCleanup(self.slauth.stop)
        self.app = FakeParcel(self.slauth, self.clock).start()
        self.addCleanup(self.app.stop)
        app = self.app.url
        self.slauth.add_user(EMAIL, PASSWORD, grants=["parcel"])
        callbacks = [app + "/auth/callback", app + "/auth/callback2"]
        self.slauth.add_client("parcel", callbacks, app="parcel", audience="parcel")
        self.slauth.add_client(
            "another-client", callbacks, app="parcel", audience="parcel"
        )
        self.slauth.add_client(
            "parcel-cli",
            ["http://127.0.0.1/callback"],
            app="parcel",
            audience="parcel",
            scopes=smoke.CLI_SCOPE.split(),
        )
        self.slauth.add_resource(app + "/api", app="parcel", audience="parcel")
        self.slauth.add_resource(app + "/elsewhere", app="parcel", audience="parcel")
        self.slauth.add_resource(app + "/mcp", app="parcel")
        self.slauth.add_resource(
            smoke.LOCAL_URL + "/api", app="parcel", audience="parcel"
        )
        self.slauth.add_client(
            "parcel-claude-code",
            ["http://127.0.0.1/callback"],
            app="parcel",
            connector=True,
            scopes=["openid", "parcel:read", "parcel:write"],
        )
        self.local_environ = {
            "PARCEL_SMOKE_ISSUER": self.slauth.url,
            "PARCEL_SMOKE_CONTENT_URL": self.app.content.url,
            "PARCEL_SMOKE_SLAUTH_COOKIE": self.slauth.cookie,
        }
        envs = {
            "production": slsmoke.Env(
                url=app,
                issuer=self.slauth.url,
                hosts=(self.app.content.url,),
                serving=smoke.PRODUCTION.serving,
                cookie=self.slauth.cookie,
            ),
            "local": smoke.local_env(self.local_environ),
        }
        patcher = mock.patch.dict(smoke.APP.envs, envs, clear=True)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.token_id, self.token = self.app.mint(EMAIL)
        self.write_users(token=self.token)

    def write_users(self, *, token=None, tables=("production", "local")) -> Path:
        path = self.root / "smoke-users.toml"
        if path.exists():
            path.unlink()
        lines = ["# Smoke users for parcel (a test file)."]
        for table in tables:
            lines += [
                "",
                f"[{table}]",
                f'email = "{EMAIL}"',
                f'password = "{PASSWORD}"  # kept',
            ]
            if token:
                lines.append(f'token = "{token}"')
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w") as handle:
            handle.write("\n".join(lines) + "\n")
        return path

    def run_smoke(self, *argv, environ=None) -> Ran:
        out, err = io.StringIO(), io.StringIO()
        code = smoke.APP.run_cli(
            list(argv),
            root=self.root,
            runner=self.runner,
            clock=self.clock,
            stdin=io.StringIO(""),
            stdout=out,
            stderr=err,
            environ=environ if environ is not None else {},
        )
        summary = None
        state = self.root / ".smoke"
        found = sorted(state.glob("*-v*.json")) + sorted(state.glob("*-untagged.json"))
        if found:
            summary = json.loads(found[-1].read_text())
        ran = Ran(code, out.getvalue(), err.getvalue(), summary)
        self.assert_no_secret(ran)
        return ran

    def production(self, *extra) -> Ran:
        return self.run_smoke("production", "--tag", TAG, *extra)

    def serve(self, tag: str) -> Ran:
        """The production smoke of another release than TAG."""
        self.app.version = tag
        self.runner.cloud_run(
            service="parcel", revision=REVISION, digest=DIGEST, tags={DIGEST: [tag]}
        )
        return self.run_smoke("production", "--tag", tag)

    def assert_no_secret(self, ran: Ran) -> None:
        """Case 11, in every case: no value the fakes handed out (tokens, codes, sessions,
        the parcel session cookie, `pcl_` tokens), no password and no content capability
        path appears in stdout, stderr, the JSON summary or any `.smoke/` file."""
        texts = [ran.out, ran.err]
        state = self.root / ".smoke"
        if state.is_dir():
            texts += [p.read_text() for p in state.iterdir() if p.is_file()]
        secrets_ = [
            *self.slauth.issued,
            PASSWORD,
            *self.app.capabilities,
            *self.app.tokens,
        ]
        secrets_ += [path.split("/")[2] for path in self.app.capabilities]
        for text in texts:
            for value in secrets_:
                self.assertNotIn(value, text, "a secret was printed or written")

    def assert_statuses(self, ran: Ran, expected: dict) -> None:
        for check_id, status in expected.items():
            self.assertEqual(
                ran.status(check_id), status, f"{check_id}: {ran.checks.get(check_id)}"
            )

    def record(self) -> str:
        """`--record`, and the id as `/deploy_app` reads it: off the first RECORD line."""
        ran = self.production("--record")
        self.assertEqual(ran.code, 0, ran.out + ran.err)
        first = next(x for x in ran.out.splitlines() if x.startswith("RECORD"))
        return first.split()[1]

    def held_record(self) -> str | None:
        lock = self.root / ".smoke/deploy-production.lock"
        return json.loads(lock.read_text())["record"] if lock.exists() else None

    def test_the_record_id_reaches_deployed_and_the_smoke(self):
        record_id = self.record()
        new = "parcel-00002-new"
        self.runner.cloud_run(
            service="parcel", revision=new, digest=DIGEST, tags={DIGEST: [TAG]}
        )
        bound = ("--record-id", record_id, "--expect-revision", new)
        ran = self.production("--deployed", *bound)
        self.assertEqual(ran.code, 0, ran.out + ran.err)
        ran = self.production(*bound)
        self.assertEqual(ran.code, 0, ran.out + ran.err)
        self.assertIsNone(self.held_record())

    def test_a_late_command_leaves_a_later_deploys_record(self):
        first = self.record()
        ran = self.production("--abandon", "--record-id", first)
        self.assertEqual(ran.code, 0, ran.out + ran.err)
        self.clock.advance(60)
        second = self.record()
        self.assertNotEqual(first, second)
        ran = self.production("--abandon", "--record-id", first)
        self.assertEqual(ran.code, 2, ran.out + ran.err)
        self.assertEqual(self.held_record(), second)
        # The control: without the id, the same late command closes the second.
        ran = self.production("--abandon")
        self.assertEqual(ran.code, 0, ran.out + ran.err)
        self.assertIsNone(self.held_record())

    # 1. A full production-profile pass.

    def test_production_pass(self):
        ran = self.production()
        self.assertEqual(ran.code, 0, ran.out + ran.err)
        ids = (
            "build.version",
            "build.digest",
            "health.ready",
            "health.content",
            "health.spa",
            "anon.me",
            "anon.mcp",
            "anon.embed",
            "signin.slauth",
            "signin.not-admin",
            "signin.session",
            "signin.cli",
            "signin.control.cli-mcp",
            "signin.control.connector-api",
            "mcp.whoami",
            "mcp.control.id-token",
            "pat.me",
            "write.page",
            "logs.errors",
            "cleanup.page",
            "cleanup.session",
            "cleanup.revoke",
            "cleanup.disconnect",
            "cleanup.signout",
        )
        self.assert_statuses(ran, dict.fromkeys(ids, "PASS"))
        self.assertEqual(sorted(ran.checks), sorted(ids))
        self.assertEqual(len(self.slauth.requests("POST", "/api/v1/account/login")), 1)
        self.assertEqual(ran.summary["sign_ins"], 1)
        self.assertEqual(ran.summary["verdict"], "PASS")
        self.assertEqual(self.app.live_parcels(), [])
        self.assertEqual(self.app.epochs.get(EMAIL), 1)
        self.assertEqual(self.slauth.sessions, {})
        self.assertIn("0 leftover(s) swept", ran.detail("write.page"))

    def test_sweep_takes_old_leftovers_only(self):
        # Listed first, so a sweep that ignored the name or the age would take them.
        other = self.app.seed("a real page", age=3600)
        young = self.app.seed("smoke-young", age=60)
        old = [self.app.seed(f"smoke-old{n}", age=3600) for n in range(6)]
        ran = self.production()
        self.assertEqual(ran.code, 0, ran.out)
        self.assertIn("5 leftover(s) swept", ran.detail("write.page"))
        live = set(self.app.live_parcels())
        self.assertEqual(len(live & set(old)), 1)
        self.assertIn(young, live)
        self.assertIn(other, live)

    def test_sweep_skips_a_time_without_an_offset(self):
        # Three days old, so read as local time on any machine it would look old.
        naive = self.app.seed("smoke-naive", age=3 * 86400, naive=True)
        ran = self.production()
        self.assertEqual(ran.code, 0, ran.out)
        self.assertIn("0 leftover(s) swept", ran.detail("write.page"))
        self.assertIn(naive, self.app.live_parcels())

    # 2. A wrong --tag.

    def test_wrong_tag_fails_build_version(self):
        ran = self.run_smoke("production", "--tag", "v2026.12.22")
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("build.version"), "FAIL")

    # 3. parcel's authorize request, checked exactly.

    def test_authorize_request_is_checked_exactly(self):
        # Each is one slauth accepts (registered there), so only the smoke's check fails it.
        cases = {
            "another resource": {"resource": "{app}/elsewhere"},
            "sends no resource": {"resource": None},
            "another client_id": {"client_id": "another-client"},
            "another redirect_uri": {"redirect_uri": "{app}/auth/callback2"},
            "sends audience": {"audience": "parcel"},
        }
        for detail, login in cases.items():
            with self.subTest(detail=detail):
                self.app.login = login
                ran = self.production("--only", "signin")
                self.assertEqual(ran.code, 1, ran.out)
                self.assertEqual(ran.status("signin.session"), "FAIL")
                self.assertIn(detail, ran.detail("signin.session"))
                self.assertEqual(ran.status("cleanup.session"), "PASS")

    # 4. The session answering for another identity.

    def test_session_for_another_identity(self):
        self.app.session_other = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("signin.session"), "FAIL")
        self.assertIn("another identity", ran.detail("signin.session"))
        self.assertEqual(ran.status("write.page"), "NOTRUN")

    # 5. MCP.

    def test_mcp_whoami_for_another_identity(self):
        self.app.mcp_other = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("mcp.whoami"), "FAIL")

    def test_mcp_whoami_is_error(self):
        self.app.mcp_is_error = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("mcp.whoami"), "FAIL")
        self.assertIn("isError", ran.detail("mcp.whoami"))

    def test_mcp_takes_an_id_token(self):
        self.app.mcp_takes_id_token = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("mcp.whoami"), "PASS")
        self.assertEqual(ran.status("mcp.control.id-token"), "FAIL")

    # The command line's sign-in.

    def test_cli_sign_in_is_parcel_clis_and_is_revoked(self):
        asked = []
        authorize = slsmoke.Slauth.authorize

        def recorded(slauth, client, redirect, **kwargs):
            if client == "parcel-cli":
                asked.append((urllib.parse.urlsplit(redirect), kwargs))
            return authorize(slauth, client, redirect, **kwargs)

        with mock.patch.object(slsmoke.Slauth, "authorize", recorded):
            ran = self.production("--only", "signin")
        self.assertEqual(ran.status("signin.cli"), "PASS", ran.out)
        ((redirect, sent),) = asked
        self.assertEqual((redirect.hostname, redirect.path), ("127.0.0.1", "/callback"))
        self.assertEqual(sent["resource"], self.app.url + "/api")
        self.assertEqual(sent["scope"], smoke.CLI_SCOPE)
        self.assertEqual(ran.status("cleanup.revoke"), "PASS")
        cli = [
            entry
            for entry in self.slauth.refresh.values()
            if entry["grant"]["client_id"] == "parcel-cli"
        ]
        self.assertEqual([entry["revoked"] for entry in cli], [True])

    def test_cli_token_refused_by_the_api_fails(self):
        self.app.refuse_cli = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("signin.cli"), "FAIL", ran.out)
        # No token the API took, so nothing for the /mcp control to say.
        self.assertEqual(ran.status("signin.control.cli-mcp"), "NOTRUN")
        self.assertEqual(ran.status("cleanup.revoke"), "PASS")

    def test_cli_token_for_another_identity_fails(self):
        self.app.cli_other = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("signin.cli"), "FAIL")
        self.assertIn("another identity", ran.detail("signin.cli"))

    def test_cli_sign_in_without_the_write_scope_fails(self):
        self.slauth.clients["parcel-cli"]["scopes"].discard("parcel:write")
        ran = self.production("--only", "signin")
        self.assertEqual(ran.status("signin.cli"), "FAIL", ran.out)
        self.assertIn("parcel:write", ran.detail("signin.cli"))

    def test_cli_sign_in_is_not_answered_by_the_web_session(self):
        # A server that takes the session for any bearer: only a request without the
        # jar's cookie finds out that it takes no command-line token at all.
        self.app.refuse_cli = True
        self.app.cookie_beats_bearer = True
        ran = self.production()
        self.assertEqual(ran.status("signin.cli"), "FAIL", ran.out)

    def test_mcp_taking_the_cli_token_fails_its_control(self):
        self.app.mcp_takes_cli = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("signin.cli"), "PASS")
        self.assertEqual(ran.status("signin.control.cli-mcp"), "FAIL")

    def test_api_taking_a_connector_token_fails_its_control(self):
        self.app.api_takes_connector = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("signin.control.connector-api"), "FAIL")
        # The same token, at /mcp, is a good one.
        self.assertEqual(ran.status("mcp.whoami"), "PASS")

    def test_cli_checks_are_left_out_for_a_release_before_them(self):
        self.app.refuse_cli = True  # such a release would fail them
        self.app.framers = []
        ran = self.serve(BEFORE_CLI)
        self.assertEqual(ran.code, 0, ran.out + ran.err)
        for left_out in (
            "signin.cli",
            "signin.control.cli-mcp",
            "signin.control.connector-api",
        ):
            self.assertIn(ran.status(left_out), (None, "SKIP"), left_out)
        self.assertEqual(ran.status("mcp.whoami"), "PASS")

    # 6. The parcel token refused.

    def test_token_refused_while_listed_fails(self):
        self.app.refuse_pcl = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("pat.me"), "FAIL")

    def test_token_refused_and_not_listed_is_notrun(self):
        self.app.tokens[self.token]["revoked"] = True
        ran = self.production()
        self.assertEqual(ran.code, 3, ran.out)
        self.assertEqual(ran.status("pat.me"), "NOTRUN")
        self.assertEqual(
            [c["class"] for c in ran.summary["checks"] if c["id"] == "pat.me"], ["pat"]
        )

    def test_token_refused_and_list_unreadable_is_notrun_pat(self):
        self.app.refuse_pcl = True
        self.app.fail_token_list = True
        ran = self.production()
        self.assertEqual(ran.code, 3, ran.out)
        self.assertEqual(ran.status("pat.me"), "NOTRUN")
        self.assertEqual(
            [c["class"] for c in ran.summary["checks"] if c["id"] == "pat.me"], ["pat"]
        )

    def test_paused_token_is_notrun(self):
        self.app.pause_pcl = True
        ran = self.production()
        self.assertEqual(ran.code, 3, ran.out)
        self.assertEqual(ran.status("pat.me"), "NOTRUN")
        self.assertIn("paused", ran.detail("pat.me"))

    # 7. The write.

    def test_publish_failing_fails_write(self):
        self.app.fail_publish = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("write.page"), "FAIL")
        self.assertEqual(ran.status("cleanup.page"), "PASS")
        self.assertIn("nothing was published", ran.detail("cleanup.page"))

    def test_publish_committed_but_failed_is_cleaned_up(self):
        other = self.app.seed("smoke-another-run", age=60)
        self.app.publish_then_500 = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("write.page"), "FAIL")
        self.assertEqual(ran.status("cleanup.page"), "PASS")
        self.assertIn("the page is gone", ran.detail("cleanup.page"))
        self.assertEqual(self.app.live_parcels(), [other])

    def test_content_without_sandbox_fails_write(self):
        self.app.no_csp = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("write.page"), "FAIL")
        self.assertIn("sandbox", ran.detail("write.page"))

    def test_content_csp_is_parsed_as_csp3(self):
        app = "https://parcel.example"
        cases = {
            # parcel's own (content/mod.rs, the CSP on every content answer).
            f"sandbox allow-scripts allow-forms allow-popups allow-popups-to-escape-sandbox "
            f"allow-modals allow-downloads; frame-ancestors {app}": True,
            "sandbox\tallow-scripts": True,
            "frame-ancestors x, sandbox allow-scripts": True,
            # Only a name's first occurrence counts, matched case-insensitively.
            "SANDBOX allow-scripts allow-same-origin; sandbox allow-scripts": False,
            "sandbox allow-scripts ALLOW-SAME-ORIGIN": False,
            # Each policy is enforced, so one that keeps the origin is enough to fail.
            "sandbox allow-scripts allow-same-origin, frame-ancestors x": False,
            "sandbox allow-scripts, sandbox allow-same-origin": False,
            "frame-ancestors x; sandboxed": False,
            "": False,
        }
        for header, expected in cases.items():
            with self.subTest(header=header):
                self.assertIs(smoke.sandboxed(header), expected)

    def test_content_csp_keeping_the_origin_fails_write(self):
        self.app.csp = "SANDBOX allow-scripts allow-same-origin; sandbox allow-scripts"
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("write.page"), "FAIL")
        self.assertIn("sandbox", ran.detail("write.page"))
        self.assertEqual(ran.status("cleanup.page"), "PASS")

    def test_a_named_app_is_tried_as_a_frame(self):
        def embeds():
            made_up = f"/embed/p/{smoke.NO_PARCEL}"
            asked = self.app.requests("GET", "/embed/.*")
            return [r for r in asked if r["path"] != made_up]

        ran = self.production()
        self.assertEqual(ran.code, 0, ran.out)
        self.assertIn("shown in another app", ran.detail("write.page"))
        asked, control = embeds()
        self.assertEqual(asked["headers"].get("referer"), smoke.FALCONER + "/")
        self.assertNotIn("referer", control["headers"])
        for request in (asked, control):
            self.assertEqual(request["headers"]["sec-fetch-dest"], "iframe")

    def test_frames_are_left_out_for_a_release_before_them(self):
        self.app.framers = []
        ran = self.serve(BEFORE_EMBED)
        self.assertEqual(ran.code, 0, ran.out + ran.err)
        self.assertIn(ran.status("anon.embed"), (None, "SKIP"))
        self.assertNotIn("another app", ran.detail("write.page"))
        self.assertEqual(self.app.requests("GET", "/embed/.*"), [])

    def test_locally_a_frame_is_tried_if_an_app_is_named(self):
        self.app.resource = smoke.LOCAL_URL + "/api"
        for framers in (["http://localhost:5179"], []):
            with self.subTest(framers=framers):
                self.app.framers = framers
                ran = self.run_smoke(
                    "local", "--url", self.app.url, environ=self.local_environ
                )
                self.assertEqual(ran.code, 0, ran.out + ran.err)
                tried = "another app" in ran.detail("write.page")
                self.assertEqual(tried, bool(framers))

    def test_a_release_that_embeds_before_the_tag_it_should_is_no_pass(self):
        # EMBED_SINCE set later than the first release that has it.
        ran = self.serve(BEFORE_EMBED)
        self.assertEqual(ran.code, 3, ran.out + ran.err)  # loud, and never a rollback
        self.assertEqual(ran.status("write.page"), "NOTRUN")
        self.assertIn("EMBED_SINCE", ran.detail("write.page"))
        self.assertEqual(ran.status("cleanup.page"), "PASS")

    def test_content_that_falconer_cant_frame_fails_write(self):
        # The embed address names Falconer, so `anon.embed` passes; the content origin
        # doesn't, so its frame stays blank.
        app = self.app.url
        for csp in (
            f"{SANDBOX}; frame-ancestors {app}",
            f"{SANDBOX}",
            f"{SANDBOX}; frame-ancestors {app} https://falconer.example",
            f"{SANDBOX}; frame-ancestors {app} {smoke.FALCONER} https://second.test",
            f"{SANDBOX}; frame-ancestors {app} {smoke.FALCONER}, frame-ancestors {app}",
        ):
            with self.subTest(csp=csp):
                self.app.csp = csp
                ran = self.production()
                self.assertEqual(ran.code, 1, ran.out)
                self.assertEqual(ran.status("anon.embed"), "PASS")
                self.assertEqual(ran.status("write.page"), "FAIL")
                self.assertIn("frame-ancestors", ran.detail("write.page"))
                self.assertEqual(ran.status("cleanup.page"), "PASS")

    def test_the_embedded_page_has_the_viewers_policy(self):
        for csp in (
            f"{SANDBOX}; frame-ancestors {self.app.url}",
            f"{SANDBOX} allow-same-origin; frame-ancestors {self.app.url} {smoke.FALCONER}",
        ):
            with self.subTest(csp=csp):
                self.app.embed_csp = csp
                ran = self.production()
                self.assertEqual(ran.code, 1, ran.out)
                self.assertEqual(ran.status("write.page"), "FAIL")
                self.assertEqual(ran.status("cleanup.page"), "PASS")

    def test_who_may_frame_a_parcel_is_exactly_two(self):
        for framers in (
            [],
            ["https://falconer.example"],
            [smoke.FALCONER, "https://second.test"],
        ):
            with self.subTest(framers=framers):
                self.app.framers = framers
                ran = self.production()
                self.assertEqual(ran.code, 1, ran.out)
                self.assertEqual(ran.status("anon.embed"), "FAIL")
        self.app.framers = [smoke.FALCONER]
        for header in (
            ("X-Frame-Options", "DENY"),
            ("Set-Cookie", "parcel_session=; Max-Age=0"),
            ("Location", "/p/nothing"),
        ):
            with self.subTest(header=header[0]):
                self.app.embed_header = header
                ran = self.production()
                self.assertEqual(ran.status("anon.embed"), "FAIL")
                self.assertIn(header[0], ran.detail("anon.embed"))

    def test_a_frame_that_isnt_held_to_the_rule_fails_write(self):
        for knob, detail in {
            "embed_takes_anyone": "no Referer",
            "embed_shows_another": "another page",
            "frame_session_everywhere": "GET /api/v1/me",
        }.items():
            with self.subTest(knob=knob):
                setattr(self.app, knob, True)
                ran = self.production()
                setattr(self.app, knob, False)
                self.assertEqual(ran.code, 1, ran.out)
                self.assertEqual(ran.status("write.page"), "FAIL")
                self.assertIn(detail, ran.detail("write.page"))
                self.assertEqual(ran.status("cleanup.page"), "PASS")

    def test_delete_that_leaves_the_page_fails_write(self):
        self.app.delete_noop = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("write.page"), "FAIL")
        self.assertIn("(deleted)", ran.detail("write.page"))

    def test_failed_update_still_cleans_up(self):
        self.app.fail_update = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("write.page"), "FAIL")
        self.assertEqual(ran.status("cleanup.page"), "PASS")
        self.assertEqual(self.app.live_parcels(), [])

    # 8. Anonymous requests.

    def test_anonymous_me_answering_fails(self):
        self.app.anon_open = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("anon.me"), "FAIL")

    def test_mcp_challenge_without_resource_metadata_fails(self):
        self.app.mcp_no_metadata = True
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("anon.mcp"), "FAIL")

    # 9. Health.

    def test_ready_503_fails_health(self):
        self.app.ready = 503
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("health.ready"), "FAIL")

    def test_spa_asset_served_as_the_index_fallback_fails(self):
        self.app.spa_asset = "/assets/index-missing.js"
        ran = self.production()
        self.assertEqual(ran.code, 1)
        self.assertEqual(ran.status("health.spa"), "FAIL")
        self.assertIn("index.html", ran.detail("health.spa"))

    def test_spa_asset_types(self):
        cases = {
            ("index-a.css", "text/css; charset=utf-8"): "PASS",
            ("index-b.js", "application/javascript"): "PASS",
            ("index-c.js", "text/plain"): "FAIL",
            ("index-d.css", "text/javascript"): "FAIL",
        }
        for (name, kind), status in cases.items():
            with self.subTest(name=name, kind=kind):
                self.app.spa_asset = "/assets/" + name
                self.app.assets = {name: kind}
                ran = self.production("--only", "health")
                self.assertEqual(ran.status("health.spa"), status, ran.out)

    # 10. --setup.

    def test_setup_mints_writes_and_is_idempotent(self):
        path = self.write_users(token=None)
        ran = self.run_smoke("production", "--setup")
        self.assertEqual(ran.code, 0, ran.out + ran.err)
        self.assertEqual(ran.status("setup.app"), "PASS")
        minted = [v for v, t in self.app.tokens.items() if v != self.token]
        self.assertEqual(len(minted), 1)
        text = path.read_text()
        self.assertIn(f'token = "{minted[0]}"', text)
        self.assertIn("# Smoke users for parcel", text)
        self.assertIn("# kept", text)
        self.assertIn("subject = ", text)
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        self.assertEqual(ran.status("cleanup.session"), "PASS")

        again = self.run_smoke("production", "--setup")
        self.assertEqual(again.code, 0, again.out + again.err)
        self.assertIn("still valid", again.detail("setup.app"))
        self.assertEqual(len(self.app.tokens), 2)

    def test_setup_revokes_a_token_it_cant_write(self):
        path = self.write_users(token=None)
        self.app.on_mint = lambda: os.chmod(path, 0o644)
        ran = self.run_smoke("production", "--setup")
        self.assertEqual(ran.code, 2, ran.out + ran.err)
        minted = [t for v, t in self.app.tokens.items() if v != self.token]
        self.assertEqual(len(minted), 1)
        self.assertTrue(minted[0]["revoked"])
        self.assertIn("the token just minted was revoked", ran.err)
        self.assertNotRegex(path.read_text(), r"(?m)^token = ")

    def test_setup_names_parcels_page_for_a_token_it_cant_write_or_revoke(self):
        self.write_users(token=None)
        self.app.throttle_token_delete = True
        # A short cause: the kit cuts a line at 300 characters, and a long one (the file's
        # path, three times over, for a wrong mode) pushes the page off the end.
        update = slsmoke.SmokeUsersFile.update

        def full(source, env, fields, table=None):
            if "token" in fields:
                raise slsmoke.KitError("the disk is full")
            return update(source, env, fields, table)

        with mock.patch.object(slsmoke.SmokeUsersFile, "update", full):
            ran = self.run_smoke("production", "--setup")
        self.assertEqual(ran.code, 2, ran.out + ran.err)
        self.assertIn('REVOKE the parcel API token "smoke"', ran.err)
        self.assertIn("by hand on parcel's /tokens page", ran.err)
        self.assertNotIn("slauth's /tokens", ran.err)

    def test_deploy_runs_are_told_apart_by_their_titles(self):
        """The kit's reader against deploy.yml's own `run-name`: a title naming the
        environment is that environment's; a plain "Deploy" could be anyone's."""
        workflow = Path(__file__).resolve().parents[1] / ".github/workflows/deploy.yml"
        run_name = re.search(r"(?m)^run-name: (.+)$", workflow.read_text()).group(1)

        def titled(environment):
            title = run_name.replace("${{ inputs.environment }}", environment)
            return title.replace("${{ inputs.image_tag }}", TAG)

        def run(title, conclusion="success", status="completed"):
            return {
                "displayTitle": title,
                "status": status,
                "conclusion": conclusion,
                "createdAt": "2026-12-22T00:00:00Z",
                "updatedAt": "2026-12-22T00:05:00Z",
            }

        ops = types.SimpleNamespace(runner=self.runner, time_left=lambda limit: limit)
        reader = smoke.ROLLBACK.deploy_runs
        since = 1_700_000_000.0  # the serving release, before every run here
        good = run(titled("production"))

        def failed(*runs):
            self.runner.gh_runs(list(runs))
            return reader.failed_since(ops, "production", since, TAG)

        mine = run(titled("production"), "failure")
        self.assertEqual(failed(mine, good), [mine])
        self.assertEqual(failed(run(titled("staging"), "failure"), good), [])
        self.assertIsNone(failed(run("Deploy", "failure"), good))
        self.assertIsNone(failed(run("Deploy")))  # no run seen as production's

        live = run(titled("production"), "", "in_progress")
        self.runner.gh_runs([live, good])
        self.assertEqual(reader.active(ops, "production"), [live])
        self.runner.gh_runs([run("Deploy", "", "in_progress"), good])
        self.assertIsNone(reader.active(ops, "production"))

    def test_setup_revokes_a_minted_token_that_doesnt_answer(self):
        path = self.write_users(token=None)
        self.app.refuse_minted = True
        ran = self.run_smoke("production", "--setup")
        self.assertEqual(ran.code, 2, ran.out + ran.err)
        self.assertEqual(ran.status("setup.app"), "FAIL")
        self.assertIn("revoked; nothing written", ran.detail("setup.app"))
        minted = [t for v, t in self.app.tokens.items() if v != self.token]
        self.assertEqual(len(minted), 1)
        self.assertTrue(minted[0]["revoked"])
        self.assertNotRegex(path.read_text(), r"(?m)^token = ")

    def test_setup_revokes_a_minted_token_whose_proof_raises(self):
        path = self.write_users(token=None)
        # No answer at all (a 500 is an answer): the kit raises.
        self.app.on_mint = lambda: self.app.drop.add("/api/v1/me")
        ran = self.run_smoke("production", "--setup")
        self.assertNotEqual(ran.code, 0, ran.out + ran.err)
        minted = [t for v, t in self.app.tokens.items() if v != self.token]
        self.assertEqual(len(minted), 1)
        self.assertTrue(minted[0]["revoked"], ran.out + ran.err)
        self.assertNotRegex(path.read_text(), r"(?m)^token = ")
        for value in self.app.tokens:
            self.assertNotIn(value, ran.out + ran.err)

    def test_setup_names_a_minted_token_it_couldnt_prove_or_revoke(self):
        """The proof raises and the revocation is refused as NOTRUN (a 429): the token
        is still live, so setup fails naming it by its grant, never its value."""
        path = self.write_users(token=None)
        self.app.on_mint = lambda: self.app.drop.add("/api/v1/me")
        self.app.throttle_token_delete = True
        ran = self.run_smoke("production", "--setup")
        self.assertEqual(ran.code, 2, ran.out + ran.err)
        self.assertIn("FAIL    setup.app:", ran.out)
        self.assertIn("revoke the parcel API token", ran.out)
        self.assertNotRegex(path.read_text(), r"(?m)^token = ")
        for value in self.app.tokens:
            self.assertNotIn(value, ran.out + ran.err)

    def test_loaded_token_is_redacted_before_any_bind(self):
        """The kit registers the credential's `token` with the redactor when it loads it,
        so a check that printed it before binding it still prints `[redacted]`."""
        check = next(c for c in smoke.APP.checks if c.id == "pat.me")
        original = check.fn

        def leaky(run):
            run.info("token " + run.credential["token"])  # before any run.bind
            original(run)

        with mock.patch.object(check, "fn", leaky):
            ran = self.production()
        self.assertEqual(ran.code, 0, ran.out)
        self.assertIn("INFO    pat.me: token [redacted]", ran.out)
        self.assertNotIn(self.token, ran.out)

    # 12. The local profile.

    def test_local_profile_leaves_out_what_a_local_stack_lacks(self):
        self.app.resource = smoke.LOCAL_URL + "/api"
        ran = self.run_smoke("local", "--url", self.app.url, environ=self.local_environ)
        self.assertEqual(ran.code, 0, ran.out + ran.err)
        for left_out in (
            "mcp.whoami",
            "mcp.control.id-token",
            "signin.control.cli-mcp",
            "signin.control.connector-api",
            "anon.mcp",
            "anon.embed",
            "build.digest",
            "logs.errors",
            "health.spa",
        ):
            self.assertIsNone(ran.status(left_out), left_out)
        self.assert_statuses(
            ran,
            dict.fromkeys(
                (
                    "build.version",
                    "health.ready",
                    "signin.session",
                    "signin.cli",
                    "pat.me",
                    "write.page",
                ),
                "PASS",
            ),
        )
        self.assertTrue(self.app.requests("GET", "/version"))
        self.assertTrue(self.app.requests("GET", "/health/ready"))

    def test_local_backend_override(self):
        backend = FakeServer(host="127.0.0.1")

        @backend.route("GET", r"/version")
        def version(request):
            return Reply.json(
                200, {"name": "parcel", "version": "dev", "commit": "1" * 40}
            )

        @backend.route("GET", r"/health/ready")
        def ready(request):
            return Reply.json(200, {"status": "ok"})

        backend.start()
        self.addCleanup(backend.stop)
        environ = {**self.local_environ, "PARCEL_SMOKE_BACKEND_URL": backend.url}
        smoke.APP.envs["local"] = smoke.local_env(environ)
        self.app.resource = smoke.LOCAL_URL + "/api"
        ran = self.run_smoke("local", "--url", self.app.url, environ=environ)
        self.assertEqual(ran.code, 0, ran.out + ran.err)
        self.assertIn("commit 111111111111", ran.detail("build.version"))
        self.assertEqual(len(backend.requests("GET", "/health/ready")), 1)
        self.assertEqual(self.app.requests("GET", "/version"), [])
        self.assertEqual(self.app.requests("GET", "/health/ready"), [])

    # 13. Sign-out.

    def test_sign_out_is_parcels_own(self):
        ran = self.production()
        self.assertEqual(ran.code, 0, ran.out)
        self.assertEqual(
            self.app.logouts, [{"everywhere": "true", "origin": self.app.url}]
        )
        self.assertEqual(self.slauth.requests("GET", "/oauth2/sessions/logout"), [])
        self.assertEqual(self.app.ended_cookie_answers, [401])
        self.assertEqual(ran.status("cleanup.session"), "PASS")

    def test_sign_out_that_keeps_the_session_is_incomplete(self):
        self.app.logout_noop = True
        ran = self.production()
        self.assertEqual(ran.code, 3, ran.out)
        self.assertEqual(ran.status("cleanup.session"), "NOTRUN")
        self.assertEqual(self.app.ended_cookie_answers, [200])


if __name__ == "__main__":
    unittest.main()
