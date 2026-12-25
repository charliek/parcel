"""slsmoke_fakes: test doubles for the smoke kit (stridelabs-ai/slauth).

Vendored byte-identical beside `slsmoke.py` (see `slsmoke.pin`). Standard library only,
loopback only, no network beyond 127.0.0.1. An app's smoke tests use them to drive its
`scripts/smoke.py` against a fake issuer and a fake app with knobs for every failure:

    slauth = FakeSlauth(host="localhost").start()     # the issuer, on its own origin
    app = FakeApp(slauth, audience="demo-api").start() # an app that trusts it
    slauth.add_user("smoke@example.test", "pw", grants=["demo"])
    slauth.add_client("demo-web", [app.url + "/auth/callback"], app="demo",
                      audience="demo-api")
    ...
    app.refuse_tokens = True                           # a knob: the next run fails

- `FakeServer`: a threaded HTTP server with a route table (`route(method, regex)`), a
  request log (`log`), and knobs: `drop` (paths whose connection is closed with no
  answer), `forced` ((method, path) -> status, with an optional `Retry-After`); a
  `Reply` with `pace` sends its body a byte at a time.
- `FakeSlauth`: the account API (password, TOTP code step, session, logout), the
  authorize endpoint with its consent screen and API, the token endpoint (authorization
  code with PKCE S256, refresh with rotation), revocation, userinfo, connected apps, PATs,
  and `/api/v1/admin/whoami`. Every value it hands out is in `issued`, so a test can assert
  none of them was printed.
- `FakeApp`: `/version`, `/health`, a bearer-protected `/api/me`, a session sign-in through
  the issuer (`/auth/login`, `/auth/callback`), `/mcp` (JSON-RPC), scratch `items`, and
  `jobs` (a billable scenario's stand-in: outcomes, busy deletes, uncertain cancels).
- `FakeStorage`: credential-less blobs; it records any request that carried a credential.
- `FakeRunner`: the kit's command runner, with canned gcloud and gh answers (and git
  passed through to the real git, for scratch repositories).
- `FakeClock`: monotonic and wall time that only `sleep` and `advance` move.

Importing this module turns off the kit's syncing of its files to disk (`slsmoke.SYNC`) in
this process: tests write many, all thrown away. A `smoke.py` run as a subprocess still syncs.
"""

from __future__ import annotations

import base64
import contextlib
import dataclasses
import hashlib
import hmac
import http.server
import json
import re
import secrets
import socket
import struct
import subprocess
import threading
import time
import urllib.parse
import urllib.request
import uuid

with contextlib.suppress(ImportError):  # the fakes work without the kit beside them
    import slsmoke

    slsmoke.SYNC = False
    slsmoke.TESTING = True

__all__ = [
    "FakeApp",
    "FakeClock",
    "FakeRunner",
    "FakeServer",
    "FakeSlauth",
    "FakeStorage",
    "Reply",
    "Request",
    "closed_url",
    "totp_now",
]


# --- plumbing -----------------------------------------------------------------------------


@dataclasses.dataclass
class Request:
    method: str
    path: str
    query: dict
    headers: dict
    body: bytes

    def header(self, name: str) -> str:
        return self.headers.get(name.lower(), "")

    def json(self):
        try:
            return json.loads(self.body or b"null")
        except ValueError:
            return None

    def form(self) -> dict:
        pairs = urllib.parse.parse_qsl(self.body.decode("utf-8", "replace"))
        return dict(pairs)

    def arg(self, name: str, default=None):
        values = self.query.get(name)
        return values[0] if values else default

    def cookie(self, name: str) -> str | None:
        for part in self.header("cookie").split(";"):
            key, _, value = part.strip().partition("=")
            if key == name:
                return value
        return None

    @property
    def bearer(self) -> str | None:
        value = self.header("authorization")
        return value[7:] if value.startswith("Bearer ") else None


@dataclasses.dataclass
class Reply:
    status: int
    body: bytes = b""
    headers: list = dataclasses.field(default_factory=list)
    pace: float = 0.0  # seconds between the body's bytes: a slow sender
    header_pace: float = 0.0  # seconds between the status line's and headers' bytes

    @classmethod
    def json(cls, status: int, value, headers=()) -> Reply:
        return cls(
            status,
            json.dumps(value).encode(),
            [("Content-Type", "application/json"), *headers],
        )

    @classmethod
    def problem(cls, status: int, code: str, headers=()) -> Reply:
        return cls(
            status,
            json.dumps(
                {"type": "about:blank", "status": status, "code": code}
            ).encode(),
            [("Content-Type", "application/problem+json"), *headers],
        )

    @classmethod
    def redirect(cls, location: str, headers=()) -> Reply:
        return cls(302, b"", [("Location", location), *headers])

    @classmethod
    def text(cls, status: int, text: str, content_type="text/html") -> Reply:
        return cls(status, text.encode(), [("Content-Type", content_type)])


def closed_url() -> str:
    """An http URL on a loopback port nothing listens on."""
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    return f"http://127.0.0.1:{port}"


class _Handler(http.server.BaseHTTPRequestHandler):
    server_version = "fake"
    sys_version = ""

    def log_message(self, *args):  # quiet
        return

    def _serve(self):
        self.server.fake._dispatch(self)

    do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = do_HEAD = _serve
    do_OPTIONS = _serve  # a CORS preflight: an app's test routes it


class FakeServer:
    """A threaded HTTP server on 127.0.0.1 with an ephemeral port. `host` is the name its
    URL uses (`localhost` gives a second origin beside 127.0.0.1)."""

    def __init__(self, *, host: str = "127.0.0.1"):
        self.host = host
        self.routes: list = []
        self.log: list = []
        self.drop: set = set()
        self.forced: dict = {}
        self.retry_after = "37"
        self.lock = threading.RLock()
        self._server = None
        self._thread = None

    @property
    def url(self) -> str:
        return f"http://{self.host}:{self._server.server_address[1]}"

    def start(self):
        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
        self._server.daemon_threads = True
        self._server.fake = self
        self._thread = threading.Thread(
            target=self._server.serve_forever,
            kwargs={"poll_interval": 0.005},
            daemon=True,
        )
        self._thread.start()
        return self

    def stop(self) -> None:
        if self._server is not None:
            self._server.shutdown()
            self._server.server_close()
            self._server = None

    def __enter__(self):
        return self.start()

    def __exit__(self, *exc):
        self.stop()

    def route(self, method: str, pattern: str):
        compiled = re.compile(pattern)

        def register(handler):
            self.routes.insert(0, (method, compiled, handler))
            return handler

        return register

    def requests(self, method: str | None = None, path: str | None = None) -> list:
        return [
            entry
            for entry in self.log
            if (method is None or entry["method"] == method)
            and (path is None or re.fullmatch(path, entry["path"]))
        ]

    def _dispatch(self, handler: _Handler) -> None:
        parts = urllib.parse.urlsplit(handler.path)
        length = int(handler.headers.get("Content-Length") or 0)
        body = handler.rfile.read(length) if length else b""
        request = Request(
            method=handler.command,
            path=parts.path,
            query=urllib.parse.parse_qs(parts.query),
            headers={k.lower(): v for k, v in handler.headers.items()},
            body=body,
        )
        with self.lock:
            self.log.append(
                {
                    "method": request.method,
                    "path": request.path,
                    "headers": dict(request.headers),
                }
            )
        if request.path in self.drop:
            handler.close_connection = True
            return
        forced = self.forced.get((request.method, request.path))
        reply = self._route(request) if forced is None else self._forced(forced)
        if reply.header_pace:
            self._slow_head(handler, reply)
            return
        handler.send_response(reply.status)
        for name, value in reply.headers:
            handler.send_header(name, value)
        handler.send_header("Content-Length", str(len(reply.body)))
        handler.end_headers()
        if request.method == "HEAD":
            return
        if not reply.pace:
            handler.wfile.write(reply.body)
            return
        for byte in reply.body:  # dribbled, until the client hangs up
            try:
                handler.wfile.write(bytes([byte]))
                handler.wfile.flush()
            except OSError:
                return
            time.sleep(reply.pace)

    @staticmethod
    def _slow_head(handler: _Handler, reply: Reply) -> None:
        """The status line and headers a byte at a time, until the client hangs up."""
        lines = [
            f"HTTP/1.0 {reply.status} Slow",
            *(f"{name}: {value}" for name, value in reply.headers),
            f"Content-Length: {len(reply.body)}",
        ]
        handler.close_connection = True
        for byte in ("\r\n".join(lines) + "\r\n\r\n").encode():
            try:
                handler.wfile.write(bytes([byte]))
                handler.wfile.flush()
            except OSError:
                return
            time.sleep(reply.header_pace)
        with contextlib.suppress(OSError):
            handler.wfile.write(reply.body)

    def _forced(self, status: int) -> Reply:
        """A forced refusal; a 429 carries `retry_after`."""
        headers = [("Retry-After", self.retry_after)] if status == 429 else []
        return Reply.problem(status, "forced", headers)

    def _route(self, request: Request) -> Reply:
        allowed = False
        for method, pattern, function in self.routes:
            match = pattern.fullmatch(request.path)
            if not match:
                continue
            if method != request.method:
                allowed = True
                continue
            with self.lock:
                return function(request, *match.groups())
        return Reply.json(405 if allowed else 404, {"error": "not found"})


# --- tokens and codes ---------------------------------------------------------------------


def _b64(value: bytes) -> str:
    return base64.urlsafe_b64encode(value).rstrip(b"=").decode()


def _s256(verifier: str) -> str:
    """A PKCE S256 challenge."""
    return _b64(hashlib.sha256(verifier.encode()).digest())


def _jwt(header: dict, claims: dict) -> str:
    return ".".join(
        [
            _b64(json.dumps(header).encode()),
            _b64(json.dumps(claims).encode()),
            _b64(b"fake-signature-" + secrets.token_bytes(8)),
        ]
    )


def _unjwt(token: str):
    try:
        head, body, _ = token.split(".")
        pad = lambda s: s + "=" * (-len(s) % 4)
        return (
            json.loads(base64.urlsafe_b64decode(pad(head))),
            json.loads(base64.urlsafe_b64decode(pad(body))),
        )
    except ValueError:
        return None, None


def totp_now(secret: str, at: float, offset: int = 0) -> str:
    """RFC 6238 (SHA-1, 30 s, 6 digits) for the base32 `secret` at time `at`."""
    key = base64.b32decode(secret.upper() + "=" * (-len(secret) % 8))
    step = int(at // 30) + offset
    digest = hmac.new(key, struct.pack(">Q", step), hashlib.sha1).digest()
    index = digest[-1] & 0x0F
    value = struct.unpack(">I", digest[index : index + 4])[0] & 0x7FFFFFFF
    return f"{value % 1_000_000:06d}"


def _loopback(url: str) -> bool:
    host = (urllib.parse.urlsplit(url).hostname or "").lower()
    return host in ("127.0.0.1", "::1", "localhost")


def _screened(url: str) -> bool:
    parts = urllib.parse.urlsplit(url)
    if parts.scheme not in ("http", "https"):
        return True
    return (parts.hostname or "") in ("127.0.0.1", "::1")


def _with_query(url: str, query: dict) -> str:
    return url + ("&" if "?" in url else "?") + urllib.parse.urlencode(query)


def _redirect_matches(registered: str, asked: str) -> bool:
    if registered == asked:
        return True
    a, b = urllib.parse.urlsplit(registered), urllib.parse.urlsplit(asked)
    if not _loopback(registered) or a.scheme != "http" or b.scheme != "http":
        return False
    # A loopback redirect matches on any port (RFC 8252 7.3).
    return (a.hostname, a.path) == (b.hostname, b.path)


# --- the issuer ---------------------------------------------------------------------------


class FakeSlauth(FakeServer):
    """A stand-in for slauth, with knobs:

    - `login_status`: force the password step's status (429 carries `retry_after`, 500);
    - `discovery_status`; `typ` (the access token's header type); `audience_override` (a
      wrong `aud`); `sub_override`; `connector_refresh` (give a connector a refresh token);
      `revoke_noop` (revocation answers 200 and revokes nothing); `logout_noop`;
      `consent_extra` (merged into the consent screen's data); `authorize_error` (an error
      code on the redirect); `rotate` (refresh rotates, default True); `expires_in`;
      `loopback_is_web` (an http(s) redirect on 127.0.0.1 or ::1 is an ordinary web app's,
      silent and with CORS, not a desktop app's screened one: default False, as slauth
      does; a connector is screened either way. `authorize_token` on such a redirect still
      wants the consent screen: sign in there with `follow_app_login`).
    """

    def __init__(
        self, *, host: str = "localhost", cookie: str = "slauth_session", clock=None
    ):
        super().__init__(host=host)
        self.cookie = cookie
        self.clock = clock or time.time
        self.users: dict = {}
        self.clients: dict = {}
        self.resources: dict = {}
        self.sessions: dict = {}
        self.challenges: dict = {}
        self.flows: dict = {}
        self.codes: dict = {}
        self.access: dict = {}
        self.refresh: dict = {}
        self.pats: dict = {}
        self.issued: list = []
        self.disconnected: list = []
        self.used_steps: dict = {}
        self.login_status: int | None = None
        self.discovery_status = 200
        self.typ = "at+jwt"
        self.audience_override = None
        self.sub_override = None
        self.connector_refresh = False
        self.revoke_noop = False
        self.logout_noop = False
        self.consent_extra: dict = {}
        self.authorize_error: str | None = None
        self.rotate = True
        self.expires_in = 900
        self.loopback_is_web = False
        self._routes()

    # Setup.

    def add_user(
        self,
        email,
        password,
        *,
        totp_secret=None,
        admin=False,
        grants=(),
        disabled=False,
    ) -> dict:
        user = {
            "id": str(uuid.uuid4()),
            "email": email,
            "password": password,
            "totp_secret": totp_secret,
            "admin": admin,
            "grants": set(grants),
            "disabled": disabled,
        }
        self.users[email] = user
        return user

    def add_client(
        self,
        client_id,
        redirects,
        *,
        app,
        audience=None,
        connector=False,
        scopes=None,
        name=None,
    ):
        self.clients[client_id] = {
            "redirects": list(redirects),
            "app": app,
            "audience": audience,
            "connector": connector,
            "scopes": set(scopes) if scopes else None,
            "name": name or client_id,
        }

    def add_resource(self, resource, *, app, audience=None):
        """An RFC 8707 resource: an MCP one (aud is the resource) or an API one."""
        self.resources[resource] = {"app": app, "audience": audience or resource}

    def mint(self, kind: str) -> str:
        value = f"{kind}_{secrets.token_urlsafe(24)}"
        self.issued.append(value)
        return value

    # What an app asks of its issuer (in process).

    def token_claims(self, token: str | None) -> dict | None:
        """The claims of a live access token, with its header under `_header`."""
        entry = self.access.get(token or "")
        if entry is None or entry.get("revoked"):
            return None
        header, claims = _unjwt(token)
        return dict(claims, _header=header)

    def pat_owner(self, token: str | None) -> str | None:
        entry = self.pats.get(token or "")
        if entry is None or entry["revoked"]:
            return None
        return entry["email"]

    def user_by_id(self, sub: str) -> dict | None:
        return next((u for u in self.users.values() if u["id"] == sub), None)

    # Helpers.

    def _session(self, request: Request) -> dict | None:
        email = self.sessions.get(request.cookie(self.cookie) or "")
        user = self.users.get(email or "")
        return user if user and not user["disabled"] else None

    def _screens(self, redirect: str) -> bool:
        web = urllib.parse.urlsplit(redirect).scheme in ("http", "https")
        return _screened(redirect) and not (web and self.loopback_is_web)

    def _same_origin(self, request: Request) -> bool:
        return request.header("origin") == self.url

    def _set_cookie(self, name: str, value: str) -> tuple:
        return ("Set-Cookie", f"{name}={value}; Path=/; HttpOnly; SameSite=Lax")

    def _clear_cookie(self, name: str) -> tuple:
        return ("Set-Cookie", f"{name}=; Path=/; Max-Age=0")

    def _signed_in(self, user: dict, extra=()) -> Reply:
        value = self.mint("session")
        self.sessions[value] = user["email"]
        return Reply.json(
            200,
            {
                "identity": {"id": user["id"], "email": user["email"]},
                "authenticated_at": self.clock(),
            },
            [self._set_cookie(self.cookie, value), *extra],
        )

    def _code_redirect(self, pending: dict) -> str:
        code = self.mint("code")
        self.codes[code] = pending
        query = {"code": code, "state": pending["state"], "iss": self.url}
        return _with_query(pending["redirect"], query)

    def _error_redirect(self, redirect: str, state: str, error: str) -> Reply:
        query = {"error": error, "state": state, "iss": self.url}
        return Reply.redirect(_with_query(redirect, query))

    def _tokens(self, grant: dict, origin: str | None) -> Reply:
        user = self.users[grant["email"]]
        client = self.clients[grant["client_id"]]
        now = int(self.clock())
        aud = self.audience_override or grant["audience"]
        claims = {
            "iss": self.url,
            "sub": self.sub_override or user["id"],
            "aud": [aud] if aud else [],
            "client_id": grant["client_id"],
            "scope": " ".join(sorted(grant["scope"])),
            "iat": now,
            "exp": now + self.expires_in,
            "jti": secrets.token_hex(8),
        }
        access = _jwt({"alg": "RS256", "typ": self.typ, "kid": "fake"}, claims)
        self.issued.append(access)
        self.access[access] = {"grant": grant}
        body = {
            "access_token": access,
            "token_type": "Bearer",
            "expires_in": self.expires_in,
            "scope": claims["scope"],
        }
        if "openid" in grant["scope"]:
            id_token = _jwt(
                {"alg": "RS256", "typ": "JWT", "kid": "fake"},
                {
                    "iss": self.url,
                    "sub": claims["sub"],
                    "aud": grant["client_id"],
                    "iat": now,
                    "exp": now + 900,
                },
            )
            self.issued.append(id_token)
            body["id_token"] = id_token
        if "offline_access" in grant["scope"] or (
            client["connector"] and self.connector_refresh
        ):
            refresh = self.mint("refresh")
            self.refresh[refresh] = {"grant": grant, "revoked": False}
            body["refresh_token"] = refresh
        headers = []
        web = {
            f"{urllib.parse.urlsplit(r).scheme}://{urllib.parse.urlsplit(r).netloc}"
            for r in client["redirects"]
            if not self._screens(r)
        }
        if origin and origin in web:
            headers.append(("Access-Control-Allow-Origin", origin))
        return Reply.json(200, body, headers)

    # The routes.

    def _routes(self) -> None:
        @self.route("GET", r"/\.well-known/openid-configuration")
        def discovery(request):
            return Reply.json(
                self.discovery_status,
                {
                    "issuer": self.url,
                    "authorization_endpoint": self.url + "/oauth2/auth",
                    "token_endpoint": self.url + "/oauth2/token",
                    "jwks_uri": self.url + "/.well-known/jwks.json",
                    "userinfo_endpoint": self.url + "/userinfo",
                },
            )

        @self.route("GET", r"/\.well-known/jwks\.json")
        def jwks(request):
            return Reply.json(200, {"keys": []})

        @self.route("GET", r"/(login|no-access|consent|registration)?")
        def page(request, *_):
            return Reply.text(200, "<!doctype html><title>auth</title>")

        @self.route("POST", r"/api/v1/account/login")
        def login(request):
            if not self._same_origin(request):
                return Reply.problem(403, "origin_refused")
            if self.login_status is not None:
                return self._forced(self.login_status)
            body = request.json() or {}
            user = self.users.get(body.get("email", ""))
            if not user or user["password"] != body.get("password") or user["disabled"]:
                return Reply.problem(400, "invalid_credentials")
            if user["totp_secret"]:
                value = self.mint("challenge")
                self.challenges[value] = user["email"]
                return Reply.json(
                    200,
                    {"second_factor_required": True, "methods": ["totp"]},
                    [self._set_cookie(self.cookie + "_challenge", value)],
                )
            return self._signed_in(user)

        @self.route("POST", r"/api/v1/account/login/second-factor")
        def second_factor(request):
            if not self._same_origin(request):
                return Reply.problem(403, "origin_refused")
            email = self.challenges.pop(
                request.cookie(self.cookie + "_challenge") or "", None
            )
            user = self.users.get(email or "")
            body = request.json() or {}
            if not user:
                return Reply.problem(400, "challenge_expired")
            now = self.clock()
            for offset in (-1, 0, 1):
                step = int(now // 30) + offset
                if body.get("code") == totp_now(user["totp_secret"], now, offset):
                    if step <= self.used_steps.get(email, -1):
                        return Reply.problem(400, "code_reused")
                    self.used_steps[email] = step
                    reply = self._signed_in(
                        user, [self._clear_cookie(self.cookie + "_challenge")]
                    )
                    payload = json.loads(reply.body)
                    payload["signed_in_with"] = "totp"
                    reply.body = json.dumps(payload).encode()
                    return reply
            return Reply.problem(400, "invalid_code")

        @self.route("GET", r"/api/v1/account/session")
        def session(request):
            user = self._session(request)
            if not user:
                return Reply.problem(401, "no_session")
            return Reply.json(
                200,
                {
                    "identity": {"id": user["id"], "email": user["email"]},
                    "authenticated_at": 0,
                },
            )

        @self.route("POST", r"/api/v1/account/logout")
        def logout(request):
            if not self._same_origin(request):
                return Reply.problem(403, "origin_refused")
            if not self.logout_noop:
                self.sessions.pop(request.cookie(self.cookie) or "", None)
            return Reply.json(
                200, {"redirect_to": "/"}, [self._clear_cookie(self.cookie)]
            )

        @self.route("GET", r"/api/v1/admin/whoami")
        def whoami(request):
            if (
                not self._same_origin(request)
                or request.header("sec-fetch-site") != "same-origin"
            ):
                return Reply.problem(403, "origin_refused")
            user = self._session(request)
            if not user:
                return Reply.problem(401, "no_session")
            return Reply.json(200, {"admin": bool(user["admin"])})

        @self.route("GET", r"/oauth2/auth")
        def authorize(request):
            client_id = request.arg("client_id", "")
            client = self.clients.get(client_id)
            redirect = request.arg("redirect_uri", "")
            if client is None or not any(
                _redirect_matches(r, redirect) for r in client["redirects"]
            ):
                return Reply.text(400, "unknown client or redirect")
            state = request.arg("state", "")
            if self.authorize_error:
                return self._error_redirect(redirect, state, self.authorize_error)
            if request.arg("code_challenge_method") != "S256" or not request.arg(
                "code_challenge"
            ):
                return self._error_redirect(redirect, state, "invalid_request")
            resource = request.arg("resource")
            if client["connector"] and request.arg("audience"):
                return self._error_redirect(redirect, state, "invalid_request")
            if resource is not None:
                known = self.resources.get(resource)
                if known is None or known["app"] != client["app"]:
                    return self._error_redirect(redirect, state, "invalid_target")
                audience = known["audience"]
            else:
                audience = request.arg("audience") or client["audience"]
            user = self._session(request)
            if user is None:
                return Reply.redirect(self.url + "/login")
            if client["app"] not in user["grants"]:
                return Reply.redirect(self.url + "/no-access")
            scope = set(request.arg("scope", "").split())
            if client["scopes"] is not None:
                scope &= client["scopes"]
            if client["connector"]:
                scope.discard("offline_access")
            pending = {
                "client_id": client_id,
                "redirect": redirect,
                "state": state,
                "challenge": request.arg("code_challenge"),
                "scope": scope,
                "asked": set(request.arg("scope", "").split()),
                "audience": audience,
                "email": user["email"],
            }
            screened = client["connector"] or self._screens(redirect)
            if screened and request.arg("prompt") == "none":
                return self._error_redirect(redirect, state, "consent_required")
            if screened:
                flow = self.mint("flow")
                self.flows[flow] = pending
                return Reply.redirect(
                    self.url + "/consent?" + urllib.parse.urlencode({"flow": flow})
                )
            return Reply.redirect(self._code_redirect(pending))

        @self.route("GET", r"/api/v1/oauth/consent")
        def consent(request):
            pending = self.flows.get(request.arg("flow", ""))
            user = self._session(request)
            if pending is None or user is None or user["email"] != pending["email"]:
                return Reply.problem(404, "flow_not_found")
            client = self.clients[pending["client_id"]]
            data = {
                "client_id": pending["client_id"],
                "client_name": client["name"],
                "client_kind": "registered",
                "client_host": None,
                "client_verified": True,
                "loopback_redirect": _loopback(pending["redirect"]),
                "app_id": client["app"],
                "app_name": client["app"].title(),
                "redirect_hosts": sorted(
                    {
                        urllib.parse.urlsplit(r).hostname or ""
                        for r in client["redirects"]
                    }
                ),
                "scopes": [
                    {"id": s, "title": s, "description": ""}
                    for s in sorted(pending["asked"])
                ],
            }
            if not client["connector"]:
                data["signed_in_as"] = user["email"]
            data.update(self.consent_extra)
            return Reply.json(200, data)

        @self.route("POST", r"/api/v1/oauth/consent/accept")
        def accept(request):
            if not self._same_origin(request):
                return Reply.problem(403, "origin_refused")
            flow = (request.json() or {}).get("flow", "")
            pending = self.flows.pop(flow, None)
            if pending is None or self._session(request) is None:
                return Reply.problem(404, "flow_not_found")
            return Reply.json(200, {"redirect_to": self._code_redirect(pending)})

        @self.route("POST", r"/oauth2/token")
        def token(request):
            form = request.form()
            origin = request.header("origin") or None
            if form.get("grant_type") == "authorization_code":
                grant = self.codes.pop(form.get("code", ""), None)
                verifier = form.get("code_verifier", "")
                expected = _s256(verifier)
                if (
                    grant is None
                    or grant["client_id"] != form.get("client_id")
                    or grant["redirect"] != form.get("redirect_uri")
                    or grant["challenge"] != expected
                ):
                    return Reply.json(400, {"error": "invalid_grant"})
                return self._tokens(grant, origin)
            if form.get("grant_type") == "refresh_token":
                entry = self.refresh.get(form.get("refresh_token", ""))
                if (
                    entry is None
                    or entry["revoked"]
                    or entry["grant"]["client_id"] != form.get("client_id")
                ):
                    return Reply.json(400, {"error": "invalid_grant"})
                if self.rotate:
                    entry["revoked"] = True
                return self._tokens(entry["grant"], origin)
            return Reply.json(400, {"error": "unsupported_grant_type"})

        @self.route("POST", r"/oauth2/revoke")
        def revoke(request):
            value = request.form().get("token", "")
            if not self.revoke_noop:
                if value in self.refresh:
                    self.refresh[value]["revoked"] = True
                if value in self.access:
                    self.access[value]["revoked"] = True
            return Reply(200)

        @self.route("GET", r"/userinfo")
        def userinfo(request):
            claims = self.token_claims(request.bearer)
            if claims is None:
                return Reply.json(
                    401, {"error": "invalid_token"}, [("WWW-Authenticate", "Bearer")]
                )
            user = self.user_by_id(claims["sub"]) or {}
            return Reply.json(200, {"sub": claims["sub"], "email": user.get("email")})

        @self.route("DELETE", r"/api/v1/oauth/connected-apps")
        def disconnect(request):
            user = self._session(request)
            if not self._same_origin(request) or user is None:
                return Reply.problem(403, "origin_refused")
            given = request.query.get("client_id") or []
            audience = [a for a in request.query.get("audience") or [] if a]
            if len(given) != 1 or not audience:  # one client, and its audience
                return Reply.problem(422, "validation_error")
            client_id = given[0]
            self.disconnected.append(client_id)
            for entry in self.access.values():
                if (
                    entry["grant"]["client_id"] == client_id
                    and entry["grant"]["email"] == user["email"]
                ):
                    entry["revoked"] = True
            return Reply.json(200, {})

        @self.route("POST", r"/api/v1/pat")
        def pat_create(request):
            user = self._session(request)
            if not self._same_origin(request) or user is None:
                return Reply.problem(401, "no_session")
            token = self.mint("slp_test")
            pat_id = str(uuid.uuid4())
            self.pats[token] = {"id": pat_id, "email": user["email"], "revoked": False}
            name = (request.json() or {}).get("name", "")
            return Reply.json(
                201, {"id": pat_id, "name": name, "prefix": token[:12], "token": token}
            )

        @self.route("DELETE", r"/api/v1/pat/([^/]+)")
        def pat_delete(request, pat_id):
            user = self._session(request)
            if not self._same_origin(request) or user is None:
                return Reply.problem(401, "no_session")
            for entry in self.pats.values():
                if entry["id"] == pat_id and entry["email"] == user["email"]:
                    entry["revoked"] = True
                    return Reply.json(200, {})
            return Reply.problem(404, "not_found")

        @self.route("POST", r"/api/v1/pat/validate")
        def pat_validate(request):
            return Reply.json(
                200, {"valid": self.pat_owner(request.bearer) is not None}
            )


# --- the app ------------------------------------------------------------------------------


_DIRECT = urllib.request.build_opener(urllib.request.ProxyHandler({}))


class FakeApp(FakeServer):
    """An app that trusts a FakeSlauth, with knobs:

    - `version`, `commit` (for `/version`); `health`, `dependency` (`/health`'s body);
    - `refuse_tokens` (every bearer refused); `other_identity` (answers for someone else);
      `pat_accepted`; `require_origin` (unsafe requests need the app's Origin);
    - `after_login` (where the callback sends the browser, e.g. off the allowlist);
    - `mcp_is_error` (tools/call answers isError);
    - `fail_create`, `fail_delete`, `busy_deletes` (that many 503s before a delete works);
    - `job_outcome` (success, internal, upstream, unclassified, never), `job_polls` (GETs
      before a job ends), `cancel_uncertain` (a job's delete answers 202 `cancelling`),
      `result_url` (where a finished job's output is, e.g. on a FakeStorage)."""

    def __init__(
        self,
        slauth: FakeSlauth,
        *,
        audience: str,
        client_id: str = "demo-web",
        mcp_resource: str | None = None,
        api_resource: str | None = None,
        host: str = "127.0.0.1",
    ):
        super().__init__(host=host)
        self.slauth = slauth
        self.audience = audience
        self.client_id = client_id
        self.mcp_resource = mcp_resource
        self.api_resource = api_resource
        self.version = "dev"
        self.commit = "0" * 40
        self.health = "ok"
        self.dependency = "ok"
        self.refuse_tokens = False
        self.other_identity = False
        self.pat_accepted = True
        self.require_origin = True
        self.after_login = "/"
        self.mcp_is_error = False
        self.fail_create = False
        self.fail_delete = False
        self.busy_deletes = 0
        self.job_outcome = "success"
        self.job_polls = 2
        self.cancel_uncertain = False
        self.result_url: str | None = None
        self.items: dict = {}
        self.jobs: dict = {}
        self.app_sessions: dict = {}
        self.pending: dict = {}
        self._routes()

    def _refusal(self, request: Request, *, unsafe: bool = False) -> Reply | None:
        """403 for an unsafe request without the app's Origin, 401 for no identity."""
        if unsafe and self.require_origin and request.header("origin") != self.url:
            return Reply.json(403, {"error": "origin"})
        if self.identity(request) is None:
            return Reply.json(401, {"error": "unauthorized"})
        return None

    def identity(self, request: Request, audience: str | None = None) -> dict | None:
        """Who the request is: a bearer (an access token for `audience`, or a PAT), or the
        app's session cookie."""
        if self.refuse_tokens and request.bearer:
            return None
        email = None
        if request.bearer:
            if request.bearer.startswith("slp_"):
                email = (
                    self.slauth.pat_owner(request.bearer) if self.pat_accepted else None
                )
            else:
                claims = self.slauth.token_claims(request.bearer)
                wanted = audience or self.audience
                if (
                    claims
                    and claims["_header"].get("typ") == "at+jwt"
                    and claims.get("iss") == self.slauth.url
                    and wanted in (claims.get("aud") or [])
                ):
                    email = (self.slauth.user_by_id(claims["sub"]) or {}).get("email")
        else:
            email = self.app_sessions.get(request.cookie("app_session") or "")
        if not email:
            return None
        if self.other_identity:
            email = "someone-else@example.test"
        user = self.slauth.users.get(email) or {"id": "other", "email": email}
        return {"sub": user["id"], "email": email}

    def _routes(self) -> None:
        @self.route("GET", r"/version")
        def version(request):
            return Reply.json(200, {"version": self.version, "commit": self.commit})

        @self.route("GET", r"/health")
        def health(request):
            return Reply.json(
                200,
                {
                    "status": self.health,
                    "dependencies": {"database": {"status": self.dependency}},
                },
            )

        @self.route("GET", r"/")
        def home(request):
            return Reply.text(200, "<!doctype html><title>app</title>")

        @self.route("GET", r"/api/me")
        def me(request):
            who = self.identity(request)
            if who is None:
                return Reply.json(
                    401, {"error": "unauthorized"}, [("WWW-Authenticate", "Bearer")]
                )
            return Reply.json(200, who)

        @self.route("GET", r"/auth/login")
        def login(request):
            verifier = secrets.token_urlsafe(32)
            state = secrets.token_urlsafe(16)
            self.pending[state] = verifier
            query = {
                "client_id": self.client_id,
                "response_type": "code",
                "redirect_uri": self.url + "/auth/callback",
                "scope": "openid email",
                "state": state,
                "code_challenge": _s256(verifier),
                "code_challenge_method": "S256",
            }
            if self.api_resource:
                query["resource"] = self.api_resource
            return Reply.redirect(
                self.slauth.url + "/oauth2/auth?" + urllib.parse.urlencode(query)
            )

        @self.route("GET", r"/auth/callback")
        def callback(request):
            verifier = self.pending.pop(request.arg("state", ""), None)
            if verifier is None or not request.arg("code"):
                return Reply.text(400, "bad callback")
            form = urllib.parse.urlencode(
                {
                    "grant_type": "authorization_code",
                    "code": request.arg("code"),
                    "redirect_uri": self.url + "/auth/callback",
                    "client_id": self.client_id,
                    "code_verifier": verifier,
                }
            ).encode()
            req = urllib.request.Request(
                f"http://127.0.0.1:{self.slauth._server.server_address[1]}/oauth2/token",
                data=form,
                method="POST",
            )
            try:
                with _DIRECT.open(req, timeout=10) as answer:
                    body = json.loads(answer.read())
            except OSError:
                return Reply.text(502, "exchange failed")
            claims = self.slauth.token_claims(body.get("access_token"))
            user = self.slauth.user_by_id((claims or {}).get("sub", "")) or {}
            if not user:
                return Reply.text(403, "no user")
            value = secrets.token_urlsafe(24)
            self.slauth.issued.append(value)
            self.app_sessions[value] = user["email"]
            return Reply.redirect(
                self.after_login,
                [("Set-Cookie", f"app_session={value}; Path=/; HttpOnly")],
            )

        @self.route("POST", r"/mcp")
        def mcp(request):
            who = self.identity(request, audience=self.mcp_resource)
            if who is None:
                return Reply.json(
                    401,
                    {"error": "unauthorized"},
                    [
                        (
                            "WWW-Authenticate",
                            f'Bearer resource_metadata="{self.url}/.well-known/oauth-protected-resource"',
                        )
                    ],
                )
            message = request.json() or {}
            method = message.get("method", "")
            if method.startswith("notifications/"):
                return Reply(202)
            if method == "initialize":
                result = {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "fake"},
                }
            elif method == "tools/list":
                result = {"tools": [{"name": "whoami"}, {"name": "ping"}]}
            elif method == "tools/call":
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
                200,
                {"jsonrpc": "2.0", "id": message.get("id"), "result": result},
                [("Mcp-Session-Id", "fake-session")],
            )

        @self.route("POST", r"/api/items")
        def item_create(request):
            if refused := self._refusal(request, unsafe=True):
                return refused
            if self.fail_create:
                return Reply.json(500, {"error": "internal"})
            item_id = secrets.token_hex(4)
            self.items[item_id] = (request.json() or {}).get("name", "")
            return Reply.json(201, {"id": item_id})

        @self.route("GET", r"/api/items/([^/]+)")
        def item_get(request, item_id):
            if refused := self._refusal(request):
                return refused
            if item_id not in self.items:
                return Reply.json(404, {"error": "not found"})
            return Reply.json(200, {"id": item_id, "name": self.items[item_id]})

        @self.route("DELETE", r"/api/items/([^/]+)")
        def item_delete(request, item_id):
            if refused := self._refusal(request, unsafe=True):
                return refused
            if self.fail_delete:
                return Reply.json(500, {"error": "internal"})
            if self.items.pop(item_id, None) is None:
                return Reply.json(404, {"error": "not found"})
            return Reply(204)

        @self.route("POST", r"/api/jobs")
        def job_create(request):
            if refused := self._refusal(request, unsafe=True):
                return refused
            job_id = secrets.token_hex(4)
            self.jobs[job_id] = {
                "name": (request.json() or {}).get("name", ""),
                "polls": 0,
                "deleted": False,
            }
            return Reply.json(201, {"id": job_id})

        @self.route("GET", r"/api/jobs")
        def job_list(request):
            if refused := self._refusal(request):
                return refused
            return Reply.json(
                200,
                [
                    {"id": k, "name": v["name"]}
                    for k, v in self.jobs.items()
                    if not v["deleted"]
                ],
            )

        @self.route("GET", r"/api/jobs/([^/]+)")
        def job_get(request, job_id):
            if refused := self._refusal(request):
                return refused
            job = self.jobs.get(job_id)
            if job is None or job["deleted"]:
                return Reply.json(404, {"error": "not found"})
            job["polls"] += 1
            if self.job_outcome == "never" or job["polls"] < self.job_polls:
                return Reply.json(
                    200, {"state": "running", "progress": min(99, job["polls"] * 10)}
                )
            if self.job_outcome == "success":
                return Reply.json(
                    200,
                    {
                        "state": "succeeded",
                        "result_url": self.result_url,
                        "cost": "$0.01",
                    },
                )
            return Reply.json(200, {"state": "failed", "error": self.job_outcome})

        @self.route("DELETE", r"/api/jobs/([^/]+)")
        def job_delete(request, job_id):
            if refused := self._refusal(request, unsafe=True):
                return refused
            if self.busy_deletes > 0:
                self.busy_deletes -= 1
                return Reply.json(503, {"error": "busy"})
            job = self.jobs.get(job_id)
            if job is None or job["deleted"]:
                return Reply.json(404, {"error": "not found"})
            job["deleted"] = True
            if self.cancel_uncertain:
                return Reply.json(202, {"state": "cancelling"})
            return Reply(204)


class FakeStorage(FakeServer):
    """Credential-less blobs (`put(path, data, content_type)`); `credentialed` lists the
    paths of any request that carried Authorization or Cookie."""

    def __init__(self, *, host: str = "127.0.0.1"):
        super().__init__(host=host)
        self.blobs: dict = {}
        self.credentialed: list = []

        @self.route("GET", r"/(.+)")
        def get(request, name):
            if request.header("authorization") or request.header("cookie"):
                self.credentialed.append(request.path)
            blob = self.blobs.get(name)
            if blob is None:
                return Reply.json(404, {"error": "not found"})
            return Reply(200, blob[0], [("Content-Type", blob[1])])

    def put(
        self, name: str, data: bytes, content_type: str = "application/octet-stream"
    ) -> str:
        self.blobs[name] = (data, content_type)
        return f"{self.url}/{name}"


# --- the command runner and the clock -----------------------------------------------------


@dataclasses.dataclass
class Result:
    code: int
    stdout: str = ""
    stderr: str = ""


class FakeRunner:
    """The kit's runner (`argv, *, cwd, timeout, stdin` -> code, stdout, stderr). Canned
    answers match on an argv prefix (and any `contains` items), latest first; git goes to
    the real git when `git` is true; anything else is "not installed" (127)."""

    def __init__(self, *, git: bool = True):
        self.git = git
        self.calls: list = []
        self.timeouts: list = []
        self.answers: list = []

    def on(self, *prefix, code: int = 0, stdout="", stderr: str = "", contains=()):
        """`stdout` may be a string, a JSON-able value, or a callable of argv."""
        self.answers.insert(0, (list(prefix), tuple(contains), code, stdout, stderr))

    def __call__(self, argv, *, cwd=None, timeout: float = 120.0, stdin=None):
        argv = list(argv)
        self.calls.append(argv)
        self.timeouts.append((argv[:2], timeout))
        for prefix, contains, code, stdout, stderr in self.answers:
            if argv[: len(prefix)] == prefix and all(item in argv for item in contains):
                if callable(stdout):
                    stdout = stdout(argv)
                if not isinstance(stdout, str):
                    stdout = json.dumps(stdout)
                return Result(code, stdout, stderr)
        if self.git and argv and argv[0] == "git":
            done = subprocess.run(
                argv,
                check=False,
                cwd=cwd,
                capture_output=True,
                text=True,
                timeout=timeout,
            )
            return Result(done.returncode, done.stdout, done.stderr)
        return Result(127)

    def cloud_run(
        self,
        *,
        service: str,
        revision: str,
        digest: str,
        tags=None,
        ready=True,
        created="2026-12-01T00:00:00Z",
        images=None,
        latest=None,
        observed=True,
        latest_ready=None,
        configured="True",
        template=None,
        generation=None,
    ):
        """gcloud answers for one Cloud Run service with `revision` at 100%, its image
        `digest`, readiness, and the artifact tags per digest (`tags`: digest -> [tag]).
        `--filter=tags:X` is as loose as gcloud's: a tag that contains X (`X.2`) counts.
        `images` are the service template's container images (full references; left out,
        the service has no template), `latest` the latest created revision (`revision` by
        default), `latest_ready` the latest ready one (the same), `observed` whether the
        service's last change is observed, `configured` its ConfigurationsReady condition
        ("False" for a template that failed, maybe before it made a revision; None for no
        such condition), `template` the revision name the template gives, if any, and
        `generation` the service's (7 with `images`, else none): every change to a service
        adds one."""
        tags = dict(tags or {})
        described = {
            "status": {"traffic": [{"revisionName": revision, "percent": 100}]}
        }
        if images is not None and generation is None:
            generation = 7
        if generation is not None:
            described["metadata"] = {"generation": generation}
        if images is not None:
            containers = [{"image": image} for image in images]
            described["spec"] = {"template": {"spec": {"containers": containers}}}
            if template is not None:
                described["spec"]["template"]["metadata"] = {"name": template}
            described["status"].update(
                observedGeneration=generation if observed else generation - 1,
                latestCreatedRevisionName=latest or revision,
                latestReadyRevisionName=latest_ready or revision,
                conditions=[{"type": "Ready", "status": "True"}]
                + [{"type": "ConfigurationsReady", "status": configured}]
                * (configured is not None),
            )
        self.on(
            "gcloud",
            "run",
            "services",
            "describe",
            service,
            stdout=described,
        )
        self.on(
            "gcloud",
            "run",
            "revisions",
            "describe",
            stdout=lambda argv: {
                "metadata": {"creationTimestamp": created},
                "status": {
                    "imageDigest": f"registry.example/app@{digest}"
                    if argv[4] == revision
                    else "",
                    "conditions": [
                        {"type": "Ready", "status": "True" if ready else "False"}
                    ],
                },
            },
        )

        def listed(argv):
            for item in argv:
                if item.startswith("--filter=version="):
                    return ",".join(tags.get(item.split("=", 2)[2], []))
                if item.startswith("--filter=tags:"):
                    wanted = item[len("--filter=tags:") :]
                    found = [
                        (digest, names)
                        for digest, names in tags.items()
                        if any(wanted in name for name in names)
                    ]
                    if "--format=value(version,tags)" in argv:
                        return "\n".join(f"{d}\t{';'.join(n)}" for d, n in found)
                    return "\n".join(d for d, _ in found)
            return ""

        self.on("gcloud", "artifacts", "docker", "images", "list", stdout=listed)
        self.on("gcloud", "--version", stdout="Google Cloud SDK (fake)")

    def gh_runs(self, runs: list):
        """`gh run list` answers from `runs` (newest first: dicts with status,
        conclusion, createdAt, updatedAt, displayTitle, databaseId); `--status` filters
        them and `--limit` cuts the page, as gh does."""

        def answer(argv):
            found = runs
            if "--status" in argv:
                wanted = argv[argv.index("--status") + 1]
                found = [r for r in runs if r.get("status") == wanted]
            if "--limit" in argv:
                found = found[: int(argv[argv.index("--limit") + 1])]
            return found

        self.on("gh", "run", "list", stdout=answer)


class FakeClock:
    """Time that moves only by `sleep` and `advance`. `time` is wall time (epoch)."""

    def __init__(self, start: float = 1_797_000_000.0):
        self.wall = start
        self.mono = 1000.0
        self.sleeps: list = []

    def now(self) -> float:
        return self.mono

    def time(self) -> float:
        return self.wall

    def sleep(self, seconds: float) -> None:
        self.sleeps.append(seconds)
        self.advance(seconds)

    def advance(self, seconds: float) -> None:
        self.wall += max(0.0, seconds)
        self.mono += max(0.0, seconds)
