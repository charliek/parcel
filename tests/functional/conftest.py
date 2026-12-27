"""Functional-test harness: the real binaries, end to end.

One session-scoped ``parcel-server`` process runs against:

* the compose Postgres (database ``parcel_functional``, recreated per session),
* the compose GCS emulator (a fresh bucket per session) — so the production
  blob-store code path is what these tests exercise,
* a small in-process OpenID provider (:class:`MockIdp`) serving three tenants,
  configured as three sign-in providers: ``test`` (a public client, any email
  domain), ``corp`` (a confidential client limited to ``corp.example``,
  with provider logout) and ``signed`` (a confidential client that signs its
  code exchange, ``private_key_jwt``, with the committed local key).

People sign in the way a browser does: ``/auth/login`` → the provider's
``/authorize`` → ``/auth/callback``, redirects followed by hand (see
:func:`sign_in`). The CLI's bearer token is an access token the ``test``
provider issued to its command-line client (:meth:`Browser.cli_token`).

The app origin is ``http://localhost:<port>`` and the content origin is
``http://127.0.0.1:<port>``: the same listener, told apart by ``Host``, which
is exactly how production splits the two origins.

Nothing is skipped when a dependency is missing: the suite fails loudly with
the command that fixes it (``docker compose up -d``). To keep two checkouts
apart, give one a Postgres and a GCS emulator of its own:
``PARCEL_FUNCTIONAL_PG_ADMIN`` with ``PARCEL_FUNCTIONAL_PG_CONTAINER`` (its
address and its container's name), and ``PARCEL_FUNCTIONAL_GCS``.
"""

from __future__ import annotations

import base64
import functools
import hashlib
import json
import os
import pty
import re
import secrets
import select
import shutil
import socket
import subprocess
import termios
import threading
import time
import uuid
from collections.abc import Callable, Iterator
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlencode, urlsplit

import httpx
import jwt
import pytest
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.hazmat.primitives.serialization import load_pem_private_key

ROOT = Path(__file__).resolve().parents[2]
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "debug"
SERVER_BIN = TARGET / "parcel-server"
CLI_BIN = TARGET / "parcel"
# The released CLIs from before the sign-in at a provider that may still be in
# use, which the server has to tell what to do (each built once, cached).
LEGACY_CLI_TAGS = ("v0.2.2", "v0.2.3")
LEGACY_CLI_DIR = ROOT / "target" / "legacy-cli"
PG_ADMIN_URL = os.environ.get(
    "PARCEL_FUNCTIONAL_PG_ADMIN", "postgres://postgres:localdev@localhost:5439/postgres"
)
# Where the suite runs its own psql. The servers under test connect by the
# address above, so naming another container alone would split the two.
PG_CONTAINER = os.environ.get("PARCEL_FUNCTIONAL_PG_CONTAINER", "parcel-postgres")
if (
    "PARCEL_FUNCTIONAL_PG_CONTAINER" in os.environ
    and "PARCEL_FUNCTIONAL_PG_ADMIN" not in os.environ
):
    raise pytest.UsageError(
        "PARCEL_FUNCTIONAL_PG_CONTAINER needs PARCEL_FUNCTIONAL_PG_ADMIN too: "
        "the same Postgres, as the servers reach it"
    )
DB_NAME = "parcel_functional"
GCS_EMULATOR = os.environ.get("PARCEL_FUNCTIONAL_GCS", "http://localhost:4447")
KID = "functional-oidc-key"
#: The committed local key, public by design (dev/slauth/README.md).
LOCAL_CLIENT_KEY = ROOT / "dev" / "slauth" / "parcel-client-key.pem"
LOCAL_CLIENT_KID = "6j887ls5AY8Kc2y344UQuxC7x-dJjhjxObRZIRbqNqg"
SIGNING_KEY = "functional-test-signing-key-0123456789abcdef"
#: What such a CLI holds: a token parcel once made. None is accepted any more.
OLD_TOKEN = "pcl_" + "x" * 32


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def _b64url(raw: bytes) -> str:
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()


def _b64url_uint(value: int) -> str:
    return _b64url(value.to_bytes((value.bit_length() + 7) // 8, "big"))


# ---------------------------------------------------------------- mock OpenID provider


def _proves(form: dict[str, str], grant: dict) -> bool:
    """Whether the PKCE verifier in ``form`` is the one ``grant`` began with."""
    verifier = form.get("code_verifier", "")
    return _b64url(hashlib.sha256(verifier.encode()).digest()) == grant["challenge"]


@dataclass
class Tenant:
    """One provider the server is configured with (``AUTH_<ID>_*``)."""

    id: str
    label: str
    client_id: str
    client_secret: str | None = None
    #: The PEM the server signs with (``AUTH_<ID>_CLIENT_KEY``).
    client_key: str | None = None
    #: The ``kid`` registered here for that key: a test changes it to be a
    #: provider that knows another key.
    registered_kid: str | None = None
    allowed_domains: str | None = None
    provider_logout: bool = False
    #: slauth's two names for the app's API: the RFC 8707 ``resource`` and the
    #: older ``audience`` word. Either asks for the same ``aud``, the word.
    #: Each server that names a resource (``AUTH_<ID>_RESOURCE``) names its
    #: own address, and all of them are known here.
    names_resource: bool = False
    resources: set[str] = field(default_factory=set)
    audience: str | None = None
    #: The command line's own client here (``AUTH_<ID>_CLI_CLIENT_ID``); its
    #: tokens' ``aud`` is ``audience``, like the web client's.
    cli_client_id: str | None = None
    #: What revoking a refresh token ends: that sign-in alone, as at slauth, or
    #: every one the person has with this client, as at Keycloak. The server
    #: is told which (``AUTH_<ID>_CLI_REVOKES_ONE``).
    revokes_one: bool = False
    #: The device grant: ``"off"``, ``"on"``, or ``"refused"`` (offered, though
    #: not to this client).
    device: str = "off"
    #: For how long after its use a spent refresh token still gets an answer
    #: (slauth: 30 s). That is a further successor, as at slauth, and the
    #: newest one works. After that, showing one ends the sign-in it was from.
    reuse_grace: float = 0
    #: An outage: every request is a 503.
    down: bool = False
    issuer: str = ""

    def env(self, app_origin: str) -> dict[str, str]:
        prefix = f"AUTH_{self.id.upper()}_"
        env = {
            f"{prefix}ISSUER": self.issuer,
            f"{prefix}CLIENT_ID": self.client_id,
            f"{prefix}LABEL": self.label,
        }
        if self.client_secret:
            env[f"{prefix}CLIENT_SECRET"] = self.client_secret
        if self.client_key:
            env[f"{prefix}CLIENT_KEY"] = self.client_key
        if self.allowed_domains:
            env[f"{prefix}ALLOWED_DOMAINS"] = self.allowed_domains
        if self.provider_logout:
            env[f"{prefix}PROVIDER_LOGOUT"] = "true"
        if self.names_resource:
            env[f"{prefix}RESOURCE"] = f"{app_origin}/api"
            self.resources.add(f"{app_origin}/api")
        if self.cli_client_id:
            env[f"{prefix}CLI_CLIENT_ID"] = self.cli_client_id
            env[f"{prefix}CLI_AUDIENCE"] = self.audience or ""
            env[f"{prefix}CLI_REVOKES_ONE"] = str(self.revokes_one).lower()
        return env


CLI_SCOPES = {"openid", "offline_access", "email", "profile", "parcel:read", "parcel:write"}


@dataclass
class CliSignIn:
    """One sign-in of a command line: what its refresh tokens renew."""

    tenant: str
    email: str
    scope: str
    #: The refresh token that works, and when each earlier one was used.
    current: str = ""
    spent: dict[str, float] = field(default_factory=dict)
    over: bool = False


class MockIdp:
    """A small OpenID provider: discovery, ``/authorize``, ``/token``,
    ``/jwks.json``, ``/userinfo`` and an ``end_session`` endpoint per tenant,
    all under ``http://127.0.0.1:<port>/<tenant>``.

    ``/authorize`` signs in whoever ``login_hint`` names (no login page), with
    what :meth:`profile` set for them; ``/token`` checks the client, the
    redirect URI and the PKCE verifier, and returns an RS256 ID token. Every
    request is recorded so tests can check what the server sent.

    As slauth does: ``/authorize`` takes ``resource`` (RFC 8707) and the
    older ``audience`` for the tenant's API, granting the same ``aud`` (the
    audience word) for either, and the tenant's own audience when neither
    is sent; a ``resource`` it doesn't know is a direct JSON 400
    ``invalid_target``, never a redirect. Every answer sent back to the
    redirect URI, success or error, carries ``iss`` (RFC 9207).

    The command line's client is a public one of its own. Its redirect address
    is exactly ``http://127.0.0.1:<any port>/callback``. It gets a refresh
    token, new at each use; showing a spent one ends the sign-in. ``/revoke``
    ends one too, and ``/device`` starts one with a code, which a test approves
    (:meth:`approve_code`). :class:`Tenant` says how each tenant differs.
    """

    def __init__(self, tenants: list[Tenant]) -> None:
        self.key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        self.tenants = {t.id: t for t in tenants}
        self._profiles: dict[tuple[str, str], dict] = {}
        self._codes: dict[str, dict] = {}
        self._access_tokens: dict[str, dict] = {}
        self._spent_jtis: set[str] = set()
        self.cli_sign_ins: list[CliSignIn] = []
        #: The command line's requests here: ``<endpoint> <grant type>``.
        self.cli_requests: list[str] = []
        #: Every code and token a command line was given.
        self.cli_secrets: list[str] = []
        self._device_codes: dict[str, dict] = {}
        #: The sign-in each code was used for, and whether the next one's answer
        #: is lost on the way.
        self._used_codes: dict[str, CliSignIn] = {}
        self.lose_the_answer = False
        self.authorize_requests: list[dict[str, str]] = []
        self.token_requests: list[dict] = []
        self.token_errors: list[str] = []
        #: Claims of each access token issued (a JWT typed ``at+jwt``).
        self.access_token_claims: list[dict] = []
        self._lock = threading.Lock()
        self._http = ThreadingHTTPServer(("127.0.0.1", 0), self._handler())
        self.base = f"http://127.0.0.1:{self._http.server_port}"
        for tenant in tenants:
            tenant.issuer = f"{self.base}/{tenant.id}"
        threading.Thread(target=self._http.serve_forever, daemon=True).start()

    def close(self) -> None:
        self._http.shutdown()

    # -- what tests control

    def profile(self, email: str, /, provider: str = "test", **claims) -> None:
        """How ``email`` signs in at ``provider`` from now on. Claims override
        the defaults (``sub``, ``email_verified: true``, a ``name``); special
        keys: ``deny=True`` refuses the sign-in (``access_denied``),
        ``email_in_id_token=False`` leaves identity claims to ``userinfo``, and
        ``answer_iss`` is the ``iss`` the answer carries instead of the
        issuer (``""``: none)."""
        with self._lock:
            self._profiles.setdefault((provider, email.lower()), {}).update(claims)

    def id_token(self, provider: str = "test", **claims) -> str:
        """An ID token this provider would issue (for "bearer JWTs are refused")."""
        tenant = self.tenants[provider]
        now = int(time.time())
        body = {"iss": tenant.issuer, "aud": tenant.client_id, "iat": now, "exp": now + 300}
        body.update(claims)
        return jwt.encode(body, self.key, algorithm="RS256", headers={"kid": KID})

    def access_token(
        self, email: str, scope: str, provider: str = "test", typ: str = "at+jwt", **claims
    ) -> str:
        """An access token this provider would issue to the command line for
        ``email``, as slauth shapes it."""
        tenant = self.tenants[provider]
        identity = self._identity(provider, email)
        now = int(time.time())
        body = {
            "iss": tenant.issuer,
            "sub": identity["sub"],
            "aud": [tenant.audience],
            "client_id": tenant.cli_client_id,
            "scope": scope,
            "email": identity["email"],
            "jti": secrets.token_urlsafe(12),
            "iat": now,
            "exp": now + 300,
            **claims,
        }
        return jwt.encode(body, self.key, algorithm="RS256", headers={"kid": KID, "typ": typ})

    def browse(self, authorize: str, email: str) -> str:
        """Sign in at an address the command line gave, as ``email``; returns
        the address the browser is sent back to. ``login_hint`` stands for
        what the person would type on the provider's page."""
        answer = httpx.get(authorize + "&" + urlencode({"login_hint": email}))
        assert answer.status_code == 302, answer.text
        return answer.headers["location"]

    def approve_code(self, user_code: str, email: str) -> None:
        """Type a device grant's ``user_code`` in and approve it, as ``email``."""
        with self._lock:
            [waiting] = [d for d in self._device_codes.values() if d["user_code"] == user_code]
            waiting["email"] = email

    def last_authorize(self, provider: str) -> dict[str, str]:
        return next(r for r in reversed(self.authorize_requests) if r["_tenant"] == provider)

    # -- the provider

    def _identity(self, provider: str, email: str) -> dict:
        local = email.split("@", 1)[0]
        defaults = {
            "sub": f"{provider}-{hashlib.sha256(email.encode()).hexdigest()[:20]}",
            "email": email,
            "email_verified": True,
            "name": local.replace(".", " ").replace("-", " ").title(),
        }
        with self._lock:
            return {**defaults, **self._profiles.get((provider, email.lower()), {})}

    def _discovery(self, tenant: Tenant) -> dict:
        issuer = tenant.issuer
        methods = ["none"]
        if tenant.client_secret:
            methods = ["client_secret_basic", "client_secret_post"]
        elif tenant.client_key:
            methods = ["none", "private_key_jwt"]  # as slauth lists them
        for_cli = {}
        if tenant.cli_client_id:
            for_cli["revocation_endpoint"] = f"{issuer}/revoke"
            if tenant.device != "off":
                for_cli["device_authorization_endpoint"] = f"{issuer}/device"
        return {
            **for_cli,
            "issuer": issuer,
            "authorization_endpoint": f"{issuer}/authorize",
            "token_endpoint": f"{issuer}/token",
            "jwks_uri": f"{issuer}/jwks.json",
            "userinfo_endpoint": f"{issuer}/userinfo",
            "end_session_endpoint": f"{issuer}/logout",
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": methods,
        }

    def _jwks(self) -> dict:
        numbers = self.key.public_key().public_numbers()
        return {
            "keys": [
                {
                    "kty": "RSA",
                    "use": "sig",
                    "alg": "RS256",
                    "kid": KID,
                    "n": _b64url_uint(numbers.n),
                    "e": _b64url_uint(numbers.e),
                }
            ]
        }

    def _authorize(
        self, tenant: Tenant, q: dict[str, str], resources: list[str]
    ) -> tuple[int, dict, str]:
        self.authorize_requests.append({**q, "_tenant": tenant.id})
        for_cli = tenant.cli_client_id is not None and q.get("client_id") == tenant.cli_client_id
        if for_cli:
            loopback = re.fullmatch(r"http://127\.0\.0\.1:\d+/callback", q.get("redirect_uri", ""))
            if not loopback:
                return 400, {}, "not this client's redirect_uri"
        elif q.get("client_id") != tenant.client_id or not q.get("redirect_uri"):
            return 400, {}, "unknown client or no redirect_uri"
        # slauth's one refusal that is not a redirect: the same fixed body for
        # any resource that isn't this client's, wherever it is in the query.
        if any(r not in tenant.resources for r in resources):
            return 400, {}, json.dumps(
                {
                    "error": "invalid_target",
                    "error_description": "resource parameter is not a recognized MCP resource",
                }
            )
        identity = self._identity(tenant.id, q.get("login_hint") or "")
        answer_iss = identity.pop("answer_iss", tenant.issuer)
        problems = [
            q.get("response_type") != "code",
            "openid" not in q.get("scope", "").split(),
            q.get("code_challenge_method") != "S256",
            not q.get("code_challenge"),
            not q.get("state"),
            not q.get("nonce"),
            not q.get("login_hint"),  # the mock has no login page
        ]
        # `audience` still works, for the tenant's own API only.
        problems.append("audience" in q and q["audience"] != tenant.audience)
        problems.append(for_cli and not set(q.get("scope", "").split()) <= CLI_SCOPES)
        redirect = q["redirect_uri"]

        def answer(**params: str) -> tuple[int, dict, str]:
            if answer_iss:
                params["iss"] = answer_iss
            return 302, {"Location": f"{redirect}?{urlencode(params)}"}, ""

        if any(problems):
            return answer(error="invalid_request", state=q.get("state", ""))
        if identity.pop("deny", False):
            return answer(error="access_denied", state=q["state"])
        code = secrets.token_urlsafe(24)
        with self._lock:
            self._codes[code] = {
                "tenant": tenant.id,
                "client_id": q["client_id"],
                "scope": q["scope"],
                "email": q["login_hint"],
                "redirect_uri": redirect,
                "nonce": q["nonce"],
                "challenge": q["code_challenge"],
                "identity": identity,
                # Whichever parameter asked (or none): the same word.
                "aud": [tenant.audience] if tenant.audience else [],
            }
            if for_cli:
                self.cli_secrets.append(code)
        return answer(code=code, state=q["state"])

    def _assertion_refusal(
        self, tenant: Tenant, form: dict[str, str], authorization: str | None
    ) -> str | None:
        """Why slauth would refuse this request's client assertion, if it would."""
        if authorization is not None or form.get("client_secret"):
            return "a second method beside the assertion"
        if form.get("client_id") != tenant.client_id:
            return "no client_id in the form"
        if (
            form.get("client_assertion_type")
            != "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
        ):
            return "no assertion"
        assertion = form.get("client_assertion", "")
        key = load_pem_private_key(tenant.client_key.encode(), None).public_key()
        try:
            if jwt.get_unverified_header(assertion).get("kid") != tenant.registered_kid:
                return "an unregistered kid"
            claims = jwt.decode(
                assertion,
                key,
                algorithms=["EdDSA"],
                audience=tenant.issuer,
                issuer=tenant.client_id,
                options={"require": ["iss", "sub", "aud", "iat", "exp", "jti"]},
            )
        except jwt.PyJWTError as e:
            return f"a bad assertion: {e}"
        if claims["sub"] != tenant.client_id or claims["exp"] - claims["iat"] > 60:
            return "another sub, or a lifetime over 60 s"
        with self._lock:
            if claims["jti"] in self._spent_jtis:
                return "a jti already spent"
            self._spent_jtis.add(claims["jti"])
        return None

    def _token(self, tenant: Tenant, form: dict[str, str], authorization: str | None) -> tuple[int, dict]:
        self.token_requests.append({**form, "_tenant": tenant.id, "_authorization": authorization})

        def refuse(error: str, why: str) -> tuple[int, dict]:
            self.token_errors.append(why)
            return 400, {"error": error, "error_description": why}

        if tenant.cli_client_id and form.get("client_id") == tenant.cli_client_id:
            if authorization is not None or "client_secret" in form:
                return refuse("invalid_client", "public client must send its client_id only")
            return self._cli_token(tenant, form, refuse)
        if tenant.client_key:
            why = self._assertion_refusal(tenant, form, authorization)
            if why:
                return refuse("invalid_client", why)
        elif tenant.client_secret:
            expected = "Basic " + base64.b64encode(
                f"{tenant.client_id}:{tenant.client_secret}".encode()
            ).decode()
            if authorization != expected:
                return refuse("invalid_client", "confidential client without Basic auth")
        elif form.get("client_id") != tenant.client_id or "client_secret" in form:
            return refuse("invalid_client", "public client must send its client_id only")
        if form.get("grant_type") != "authorization_code":
            return refuse("unsupported_grant_type", form.get("grant_type", ""))
        grant = self._redeem(tenant, form)
        if isinstance(grant, str):
            return refuse("invalid_grant", grant)

        identity = dict(grant["identity"])
        in_id_token = identity.pop("email_in_id_token", True)
        claims = {"sub": identity["sub"], "nonce": grant["nonce"]}
        if in_id_token:
            claims.update({k: v for k, v in identity.items() if k != "sub"})
        now = int(time.time())
        at_claims = {
            "iss": tenant.issuer,
            "sub": identity["sub"],
            "aud": grant["aud"],
            "client_id": tenant.client_id,
            "jti": secrets.token_urlsafe(12),
            "iat": now,
            "exp": now + 300,
        }
        access_token = jwt.encode(
            at_claims, self.key, algorithm="RS256", headers={"kid": KID, "typ": "at+jwt"}
        )
        with self._lock:
            self._access_tokens[access_token] = identity
            self.access_token_claims.append(at_claims)
        return 200, {
            "access_token": access_token,
            "token_type": "Bearer",
            "expires_in": 300,
            "id_token": self.id_token(tenant.id, **claims),
        }

    def _redeem(self, tenant: Tenant, form: dict[str, str]) -> dict | str:
        """The grant of a code, which is used up by this, or what is wrong."""
        with self._lock:
            grant = self._codes.pop(form.get("code", ""), None)  # single use
        if grant is None or grant["tenant"] != tenant.id:
            return "unknown or reused code"
        if form.get("client_id", grant["client_id"]) != grant["client_id"]:
            return "another client's code"
        if form.get("redirect_uri") != grant["redirect_uri"]:
            return "redirect_uri differs from /authorize"
        if not _proves(form, grant):
            return "PKCE verifier does not match the challenge"
        return grant

    def _cli_token(
        self, tenant: Tenant, form: dict[str, str], refuse: Callable[[str, str], tuple[int, dict]]
    ) -> tuple[int, dict]:
        grant_type = form.get("grant_type", "")
        self.cli_requests.append(f"token {grant_type.rsplit(':', 1)[-1]}")
        nonce = None
        if grant_type == "authorization_code":
            if used := self._used_codes.get(form.get("code", "")):
                used.over = True  # as slauth
            grant = self._redeem(tenant, form)
            if isinstance(grant, str):
                return refuse("invalid_grant", grant)
            nonce = grant["nonce"]
        elif grant_type == "urn:ietf:params:oauth:grant-type:device_code":
            with self._lock:
                grant = self._device_codes.get(form.get("device_code", ""))
                if used := self._used_codes.get(form.get("device_code", "")):
                    used.over = True  # as slauth
                if grant is None or grant["tenant"] != tenant.id:
                    return refuse("invalid_grant", "unknown or used device code")
                if not _proves(form, grant):
                    return refuse("invalid_grant", "PKCE verifier does not match the challenge")
                if grant["email"] is None:
                    return refuse("authorization_pending", "nobody approved it yet")
                del self._device_codes[form["device_code"]]
        elif grant_type == "refresh_token":
            return self._cli_refresh(tenant, form.get("refresh_token", ""), refuse)
        else:
            return refuse("unsupported_grant_type", grant_type)
        sign_in = CliSignIn(tenant.id, grant["email"], grant["scope"])
        with self._lock:
            self.cli_sign_ins.append(sign_in)
            code = form.get("device_code") or form.get("code")
            if code is not None:
                self._used_codes[code] = sign_in
        return self._cli_tokens(tenant, sign_in, nonce)

    def _cli_refresh(
        self, tenant: Tenant, token: str, refuse: Callable[[str, str], tuple[int, dict]]
    ) -> tuple[int, dict]:
        with self._lock:
            sign_in = self._cli_sign_in_of(tenant, token)
            if sign_in is None or sign_in.over:
                return refuse("invalid_grant", "unknown refresh token, or its sign-in is over")
            if token in sign_in.spent:
                if time.time() - sign_in.spent[token] > tenant.reuse_grace:
                    sign_in.over = True
                    return refuse("invalid_grant", "a spent refresh token: the sign-in is over")
            else:
                sign_in.spent[token] = time.time()
        return self._cli_tokens(tenant, sign_in, None)

    def _cli_sign_in_of(self, tenant: Tenant, token: str) -> CliSignIn | None:
        held = (s for s in self.cli_sign_ins if token and token in (s.current, *s.spent))
        return next((s for s in held if s.tenant == tenant.id), None)

    def _cli_tokens(
        self, tenant: Tenant, sign_in: CliSignIn, nonce: str | None
    ) -> tuple[int, dict]:
        identity = self._identity(tenant.id, sign_in.email)
        access_token = self.access_token(sign_in.email, sign_in.scope, tenant.id)
        claims = {k: identity[k] for k in ("sub", "email", "email_verified", "name")}
        if nonce is not None:
            claims["nonce"] = nonce
        id_token = self.id_token(
            tenant.id, aud=tenant.cli_client_id, auth_time=int(time.time()), **claims
        )
        answer = {
            "access_token": access_token,
            "token_type": "Bearer",
            "expires_in": 300,
            "scope": sign_in.scope,
            "id_token": id_token,
        }
        with self._lock:
            if "offline_access" in sign_in.scope.split():
                sign_in.current = answer["refresh_token"] = f"rt_{secrets.token_urlsafe(24)}"
                self.cli_secrets.append(sign_in.current)
            self.cli_secrets += [access_token, id_token]
        return 200, answer

    def _revoke(self, tenant: Tenant, form: dict[str, str]) -> tuple[int, dict]:
        self.cli_requests.append("revoke")
        if form.get("client_id") != tenant.cli_client_id or "client_secret" in form:
            return 401, {"error": "invalid_client"}
        with self._lock:
            ended = self._cli_sign_in_of(tenant, form.get("token", ""))
            for sign_in in self.cli_sign_ins if ended else []:
                same_person = (sign_in.tenant, sign_in.email) == (tenant.id, ended.email)
                if sign_in is ended or (same_person and not tenant.revokes_one):
                    sign_in.over = True
        return 200, {}  # whatever the token was (RFC 7009)

    def _begin_device(self, tenant: Tenant, form: dict[str, str]) -> tuple[int, dict]:
        self.cli_requests.append("device")
        if form.get("client_id") != tenant.cli_client_id:
            return 401, {"error": "invalid_client"}
        if tenant.device == "refused":
            return 400, {"error": "unauthorized_client"}
        if form.get("resource") not in (None, *tenant.resources):
            return 400, {"error": "invalid_target"}
        if not set(form.get("scope", "").split()) <= CLI_SCOPES:
            return 400, {"error": "invalid_scope"}
        if form.get("code_challenge_method") != "S256" or not form.get("code_challenge"):
            return 400, {"error": "invalid_request"}
        letters = "".join(secrets.choice("BCDFGHJKLMNPQRSTVWXZ") for _ in range(8))
        code = {
            "tenant": tenant.id,
            "scope": form["scope"],
            "challenge": form["code_challenge"],
            "user_code": f"{letters[:4]}-{letters[4:]}",
            "email": None,
        }
        device_code = f"dc_{secrets.token_urlsafe(24)}"
        with self._lock:
            self._device_codes[device_code] = code
            self.cli_secrets.append(device_code)
        return 200, {
            "device_code": device_code,
            "user_code": code["user_code"],
            "verification_uri": f"{tenant.issuer}/activate",
            "expires_in": 60,
            "interval": 1,
        }

    def _userinfo(self, authorization: str | None) -> tuple[int, dict]:
        token = (authorization or "").removeprefix("Bearer ")
        with self._lock:
            identity = self._access_tokens.get(token)
        if identity is None:
            return 401, {"error": "invalid_token"}
        return 200, identity

    def _handler(self):
        idp = self

        class Handler(BaseHTTPRequestHandler):
            def _send(self, status: int, body: dict | str = "", headers: dict | None = None):
                raw = (json.dumps(body) if isinstance(body, dict) else body).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Cache-Control", "no-store")
                for k, v in (headers or {}).items():
                    self.send_header(k, v)
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def _route(self) -> tuple[Tenant | None, str, dict[str, list[str]]]:
                parts = urlsplit(self.path)
                tenant_id, _, rest = parts.path.lstrip("/").partition("/")
                return idp.tenants.get(tenant_id), rest, parse_qs(parts.query)

            def do_GET(self):  # noqa: N802 (http.server naming)
                tenant, rest, multi = self._route()
                query = {k: v[0] for k, v in multi.items()}
                if tenant is None:
                    return self._send(404, {"error": "no such tenant"})
                if tenant.down:
                    return self._send(503)
                if rest == ".well-known/openid-configuration":
                    return self._send(200, idp._discovery(tenant))
                if rest == "jwks.json":
                    return self._send(200, idp._jwks())
                if rest == "authorize":
                    status, headers, text = idp._authorize(
                        tenant, query, multi.get("resource", [])
                    )
                    return self._send(status, text, headers)
                if rest == "userinfo":
                    return self._send(*idp._userinfo(self.headers.get("Authorization")))
                return self._send(404, {"error": "not found"})

            def do_POST(self):  # noqa: N802
                tenant, rest, _ = self._route()
                length = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(length).decode()
                if tenant is not None and tenant.down:
                    return self._send(503)
                posts = ["token", "revoke", "device"] if tenant and tenant.cli_client_id else ["token"]
                if tenant is None or rest not in posts:
                    return self._send(404, {"error": "not found"})
                if not self.headers.get("Content-Type", "").startswith(
                    "application/x-www-form-urlencoded"
                ):
                    return self._send(400, {"error": "invalid_request"})
                form = {k: v[0] for k, v in parse_qs(body).items()}
                if rest == "revoke":
                    return self._send(*idp._revoke(tenant, form))
                if rest == "device":
                    return self._send(*idp._begin_device(tenant, form))
                answer = idp._token(tenant, form, self.headers.get("Authorization"))
                if idp.lose_the_answer and answer[0] == 200:
                    idp.lose_the_answer = False
                    self.close_connection = True
                    return None
                return self._send(*answer)

            def log_message(self, *_args):
                pass

        return Handler


TENANTS = [
    # Like slauth: the server names the API with `resource`.
    Tenant(
        id="test",
        label="Test IdP",
        client_id="parcel-functional",
        names_resource=True,
        audience="parcel",
        cli_client_id="parcel-cli-functional",
    ),
    Tenant(
        id="corp",
        label="Corp SSO",
        client_id="parcel-corp",
        client_secret="corp-secret",
        allowed_domains="corp.example",
        provider_logout=True,
    ),
    # slauth once it registers parcel as a confidential client.
    Tenant(
        id="signed",
        label="Signed SSO",
        client_id="parcel-signed",
        client_key=LOCAL_CLIENT_KEY.read_text(),
        registered_kid=LOCAL_CLIENT_KID,
        provider_logout=True,
    ),
]


@pytest.fixture(scope="session")
def idp() -> Iterator[MockIdp]:
    provider = MockIdp(TENANTS)
    yield provider
    provider.close()


# ---------------------------------------------------------------- the server


def _psql(sql: str, database: str = "postgres") -> str:
    result = subprocess.run(
        [
            "docker", "exec", "-i", PG_CONTAINER,
            "psql", "-U", "postgres", "-d", database, "-v", "ON_ERROR_STOP=1", "-At",
        ],
        input=sql,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        pytest.fail(
            f"psql failed in {PG_CONTAINER} — is the compose Postgres up?\n"
            f"  run: docker compose up -d\n{result.stderr}",
            pytrace=False,
        )
    return result.stdout


def _recreate_database() -> str:
    """Drop and recreate parcel_functional via psql inside the compose container."""
    _psql(f"DROP DATABASE IF EXISTS {DB_NAME} WITH (FORCE);\nCREATE DATABASE {DB_NAME};\n")
    return PG_ADMIN_URL.rsplit("/", 1)[0] + f"/{DB_NAME}"


def _create_bucket() -> str:
    name = f"parcel-functional-{uuid.uuid4().hex[:12]}"
    try:
        response = httpx.post(
            f"{GCS_EMULATOR}/storage/v1/b?project=functional", json={"name": name}, timeout=5
        )
    except httpx.HTTPError as e:
        pytest.fail(
            f"fake-gcs-server is not reachable at {GCS_EMULATOR} ({e}).\n"
            "  run: docker compose up -d fake-gcs",
            pytrace=False,
        )
    assert response.status_code in (200, 201), response.text
    return name


def _build_binaries() -> None:
    if os.environ.get("PARCEL_FUNCTIONAL_SKIP_BUILD"):
        return
    # mise pins the toolchain locally; CI puts the pinned cargo on PATH itself.
    cargo = ["mise", "exec", "--", "cargo"] if shutil.which("mise") else ["cargo"]
    subprocess.run(
        [*cargo, "build", "-p", "parcel-server", "-p", "parcel-cli"],
        cwd=ROOT,
        check=True,
    )


class Browser(httpx.Client):
    """A signed-in person's browser on the app origin: it keeps the session
    cookie, and like a browser it sends ``Origin`` on every non-GET request
    (cookie-authenticated writes need it)."""

    def __init__(self, server: Server, email: str) -> None:
        def add_origin(request: httpx.Request) -> None:
            if request.method not in ("GET", "HEAD", "OPTIONS"):
                request.headers.setdefault("Origin", server.app_url)

        super().__init__(
            base_url=server.app_url,
            timeout=30,
            follow_redirects=False,
            event_hooks={"request": [add_origin]},
        )
        self.server = server
        self.email = email
        self.landed: str | None = None

    def cli_token(self, scope: str = "openid parcel:read parcel:write", **claims) -> str:
        """The access token this person's command line gets at the provider."""
        return self.server.idp.access_token(self.email, scope, **claims)

    def me(self) -> httpx.Response:
        return self.get("/api/v1/me")


@dataclass
class Server:
    app_url: str
    content_url: str
    idp: MockIdp
    bucket: str
    log_path: Path
    process: subprocess.Popen = field(repr=False)

    def client(self, token: str | None = None) -> httpx.Client:
        """A plain API client: with a bearer token, or anonymous."""
        headers = {"Authorization": f"Bearer {token}"} if token else {}
        return httpx.Client(base_url=self.app_url, headers=headers, timeout=30)

    def content(self) -> httpx.Client:
        """A client for the content origin (no credentials, like a browser frame)."""
        return httpx.Client(timeout=30, follow_redirects=False)

    def sql(self, statement: str) -> str:
        """Run SQL against the server's database (for what has no API yet)."""
        return _psql(statement, DB_NAME)

    def begin_sign_in(
        self,
        browser: Browser,
        email: str | None,
        provider: str = "test",
        return_to: str = "/",
    ) -> httpx.Response:
        """``/auth/login`` → the provider → its callback address, by hand.
        Returns the server's last answer: the callback's redirect, or the
        login's when it never reached the provider."""
        params = {"provider": provider, "return_to": return_to}
        if email:
            params["login_hint"] = email
        login = browser.get("/auth/login", params=params)
        assert login.status_code == 303, login.text
        authorize = login.headers["location"]
        if not authorize.startswith(self.idp.tenants[provider].issuer):
            return login
        at_provider = httpx.get(authorize, timeout=30)  # its own origin: no parcel cookies
        assert at_provider.status_code == 302, at_provider.text
        callback = at_provider.headers["location"]
        # The first provider's address; each further one has its own.
        first = next(iter(self.idp.tenants))
        path = "/auth/callback" if provider == first else f"/auth/callback/{provider}"
        assert callback.startswith(f"{self.app_url}{path}?"), callback
        answer = browser.get(callback)
        assert answer.status_code == 303, answer.text
        return answer

    def sign_in(
        self,
        email: str,
        /,
        provider: str = "test",
        return_to: str = "/",
        browser: Browser | None = None,
        **profile,
    ) -> Browser:
        """Sign ``email`` in through ``provider`` and return the browser
        holding its session. ``profile`` claims go to the provider first."""
        if profile:
            self.idp.profile(email, provider, **profile)
        browser = browser or Browser(self, email)
        answer = self.begin_sign_in(browser, email, provider, return_to)
        landed = answer.headers["location"]
        assert landed == return_to, f"sign-in of {email} via {provider} landed on {landed}"
        browser.landed = landed
        return browser


def signin_error(response: httpx.Response) -> str | None:
    """The ``error`` code of a redirect to ``/signin``, or None."""
    location = urlsplit(response.headers.get("location", ""))
    if location.path != "/signin":
        return None
    return parse_qs(location.query).get("error", [None])[0]


# Page data limits, small so the 413 paths are cheap to reach.
MAX_DATA_VALUE_BYTES = 8 * 1024
MAX_DATA_BYTES = 32 * 1024

LIMITS = {
    # Small enough that limit tests stay fast, large enough for real pages.
    "PARCEL_MAX_ENTRY_BYTES": str(2 * 1024 * 1024),
    "PARCEL_MAX_FILE_BYTES": str(1024 * 1024),
    "PARCEL_MAX_UPLOAD_BYTES": str(4 * 1024 * 1024),
    "PARCEL_MAX_FILES_PER_UPLOAD": "40",
    "PARCEL_MAX_DATA_VALUE_BYTES": str(MAX_DATA_VALUE_BYTES),
    "PARCEL_MAX_DATA_BYTES": str(MAX_DATA_BYTES),
}


def _start_server(
    idp: MockIdp,
    database_url: str,
    bucket: str,
    log_dir: Path,
    extra: dict[str, str],
    port: int | None = None,
) -> Server:
    port = port or _free_port()
    log_path = log_dir / "parcel-server.log"
    env = {
        "PATH": os.environ["PATH"],
        "HOME": os.environ.get("HOME", "/tmp"),
        "APP_ENV": "development",  # allows the provider's http:// issuer
        "RUST_LOG": "info,parcel_server=debug",
        "BIND_ADDR": f"127.0.0.1:{port}",
        "DATABASE_URL": database_url,
        "PARCEL_APP_ORIGIN": f"http://localhost:{port}",
        "PARCEL_CONTENT_ORIGIN": f"http://127.0.0.1:{port}",
        "PARCEL_CONTENT_SIGNING_KEY": SIGNING_KEY,
        "AUTH_MODE": "oidc",
        "AUTH_PROVIDERS": ",".join(t.id for t in idp.tenants.values()),
        "BLOB_BACKEND": "gcs",
        "GCS_BUCKET": bucket,
        "GCS_PREFIX": "functional",
        "STORAGE_EMULATOR_HOST": GCS_EMULATOR,
        **LIMITS,
        **{
            k: v
            for t in idp.tenants.values()
            for k, v in t.env(f"http://localhost:{port}").items()
        },
        **extra,
    }
    with open(log_path, "w") as log:
        # Run from a scratch directory so the repo's .env can't leak in.
        process = subprocess.Popen(
            [str(SERVER_BIN), "serve"],
            env=env,
            stdout=log,
            stderr=subprocess.STDOUT,
            cwd=log_path.parent,
        )
    app_url = f"http://localhost:{port}"
    deadline = time.time() + 30
    while True:
        if process.poll() is not None:
            pytest.fail(f"parcel-server exited early:\n{log_path.read_text()}", pytrace=False)
        try:
            if httpx.get(f"{app_url}/health/ready", timeout=1).status_code == 200:
                break
        except httpx.HTTPError:
            pass
        if time.time() > deadline:
            process.kill()
            pytest.fail(f"parcel-server never became ready:\n{log_path.read_text()}", pytrace=False)
        time.sleep(0.2)
    return Server(
        app_url=app_url,
        content_url=f"http://127.0.0.1:{port}",
        idp=idp,
        bucket=bucket,
        log_path=log_path,
        process=process,
    )


def _stop(server: Server) -> None:
    server.process.terminate()
    try:
        server.process.wait(timeout=10)
    except subprocess.TimeoutExpired:
        server.process.kill()


@dataclass
class Backing:
    database_url: str
    bucket: str


@pytest.fixture(scope="session")
def backing() -> Backing:
    _build_binaries()
    return Backing(database_url=_recreate_database(), bucket=_create_bucket())


@pytest.fixture(scope="session")
def server(
    idp: MockIdp, backing: Backing, tmp_path_factory: pytest.TempPathFactory
) -> Iterator[Server]:
    running = _start_server(
        idp, backing.database_url, backing.bucket, tmp_path_factory.mktemp("server"), {}
    )
    yield running
    _stop(running)


@pytest.fixture(scope="session")
def no_public_server(
    server: Server, idp: MockIdp, backing: Backing, tmp_path_factory: pytest.TempPathFactory
) -> Iterator[Server]:
    """A second server with ``PARCEL_ALLOW_PUBLIC=false`` on the same database
    and bucket, so a parcel made public through ``server`` shows how this one
    treats it."""
    running = _start_server(
        idp,
        backing.database_url,
        backing.bucket,
        tmp_path_factory.mktemp("no-public-server"),
        {"PARCEL_ALLOW_PUBLIC": "false"},
    )
    yield running
    _stop(running)


#: An app that may show parcels in a frame. Nothing answers there: the tests
#: send what a browser would, and read what comes back.
NAMED_APP = "http://localhost:9"


@pytest.fixture(scope="session")
def embed_server(
    server: Server, idp: MockIdp, backing: Backing, tmp_path_factory: pytest.TempPathFactory
) -> Iterator[Server]:
    """A second server with ``PARCEL_EMBED_ORIGINS`` set, on the same database
    and bucket."""
    running = _start_server(
        idp,
        backing.database_url,
        backing.bucket,
        tmp_path_factory.mktemp("embed-server"),
        {"PARCEL_EMBED_ORIGINS": NAMED_APP},
    )
    yield running
    _stop(running)


def unique_email(name: str, domain: str = "example.com") -> str:
    slug = "-".join(name.lower().split()) or "person"
    return f"{slug}-{uuid.uuid4().hex[:8]}@{domain}"


@pytest.fixture
def people(server: Server) -> Iterator[Callable[..., Browser]]:
    """Sign a new person in: ``people("Ada Lovelace")`` → their browser.
    Takes ``email=``, ``provider=`` and provider claims (``name=`` defaults
    to the one given)."""
    opened: list[Browser] = []

    def sign_in(name: str = "Functional Tester", email: str | None = None, **kw) -> Browser:
        email = email or unique_email(name)
        kw.setdefault("name", name)
        browser = server.sign_in(email, **kw)
        opened.append(browser)
        return browser

    yield sign_in
    for browser in opened:
        browser.close()


@pytest.fixture
def owner(people) -> Browser:
    """The test's main user, signed in on the web."""
    return people("Functional Tester")


@pytest.fixture
def api(owner: Browser) -> Browser:
    """The owner's browser session, for API calls."""
    return owner


@pytest.fixture
def user(owner: Browser) -> str:
    """The owner's bearer token: the provider's access token for the CLI."""
    return owner.cli_token()


@pytest.fixture
def stranger(people) -> Browser:
    """A second signed-in user, who owns none of the test's parcels."""
    return people("Sam Stranger")


def content_token(content_url: str) -> str:
    """The capability token in a content URL (``…/v/<token>/<path>``)."""
    return content_url.split("/v/", 1)[1].split("/", 1)[0]


def query_of(url: str) -> dict[str, str]:
    return {k: v[0] for k, v in parse_qs(urlsplit(url).query).items()}


class Terminal:
    """A command on a terminal of its own, with the test as the person at it."""

    def __init__(self, argv: list[str], env: dict[str, str], cwd: Path) -> None:
        self._mine, end = pty.openpty()
        self._name = os.ttyname(end)
        self.process = subprocess.Popen(argv, env=env, cwd=cwd, stdin=end, stdout=end, stderr=end)
        os.close(end)
        self.screen = ""

    def _read(self) -> bool:
        try:
            chunk = os.read(self._mine, 4096)
        except OSError:  # nobody has the other end open any more
            return False
        self.screen += chunk.decode(errors="replace").replace("\r\n", "\n")
        return bool(chunk)

    def wait_for(self, pattern: str) -> re.Match[str]:
        """Read until ``pattern`` is on the screen."""
        deadline = time.time() + 20
        while (found := re.search(pattern, self.screen)) is None:
            ready, _, _ = select.select([self._mine], [], [], 0.2)
            assert not ready or self._read(), f"it ended without {pattern!r}:\n{self.screen}"
            assert time.time() < deadline, f"no {pattern!r} on:\n{self.screen}"
        return found

    def type(self, line: str) -> None:
        os.write(self._mine, f"{line}\n".encode())

    def stall(self) -> None:
        """As Ctrl-S does: from here on whatever writes to this terminal waits."""
        end = os.open(self._name, os.O_RDWR | os.O_NOCTTY)
        termios.tcflow(end, termios.TCOOFF)
        os.close(end)

    def close(self) -> None:
        """End it here, without reading the rest."""
        self.process.kill()
        self.process.wait()
        os.close(self._mine)

    def finish(self) -> int:
        deadline = time.time() + 20
        while True:
            ready, _, _ = select.select([self._mine], [], [], 0.2)
            if ready and not self._read():
                break
            if time.time() > deadline:
                self.process.kill()
                self.process.wait()
                pytest.fail(f"still running, with:\n{self.screen}")
        os.close(self._mine)
        return self.process.wait(timeout=20)


def stand_in_openers(bin_dir: Path) -> Path:
    """Make ``bin_dir``, with browser openers that open nothing and write the
    address to the file that is returned."""
    bin_dir.mkdir()
    seen = bin_dir / "opened"
    for name in ("xdg-open", "gio", "gnome-open", "kde-open", "wslview", "open"):
        opener = bin_dir / name
        opener.write_text(f"#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{seen}'\n")
        opener.chmod(0o755)
    return seen


@dataclass
class Cli:
    """Runs the `parcel` binary with an isolated HOME and config dir."""

    server: Server
    home: Path
    binary: Path = CLI_BIN
    # Put first on PATH (e.g. stand-in browser openers).
    bin_dir: Path | None = None

    def env(self, token: str | None) -> dict[str, str]:
        path = os.environ["PATH"]
        if self.bin_dir is not None:
            path = f"{self.bin_dir}{os.pathsep}{path}"
        env = {
            "PATH": path,
            "HOME": str(self.home),
            "XDG_CONFIG_HOME": str(self.home / ".config"),
            "PARCEL_CONFIG_DIR": str(self.home / ".config" / "parcel"),
            "PARCEL_SERVER": self.server.app_url,
            "NO_COLOR": "1",
        }
        if token:
            env["PARCEL_TOKEN"] = token
        return env

    def run(
        self,
        *args: str,
        token: str | None = None,
        input: str | None = None,
        cwd: Path | None = None,
        check: bool = True,
    ) -> subprocess.CompletedProcess[str]:
        result = subprocess.run(
            [str(self.binary), *args],
            env=self.env(token),
            input=input,
            capture_output=True,
            text=True,
            cwd=cwd or self.home,
            timeout=60,
            check=False,
        )
        if check and result.returncode != 0:
            raise AssertionError(
                f"parcel {' '.join(args)} exited {result.returncode}\n"
                f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
            )
        return result

    def login(
        self, email: str, *args: str, answer: Callable[[str], str] = lambda address: address
    ) -> subprocess.CompletedProcess[str]:
        """``parcel login`` as somebody does it on a machine without a browser:
        sign in at the address it gives, as ``email``, and paste the one the
        browser ends on. ``answer`` changes what is pasted."""
        process = subprocess.Popen(
            [str(self.binary), "login", "--no-browser", "--yes", *args],
            env=self.env(None), cwd=self.home, text=True,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        said = ""
        for line in process.stderr:
            said += line
            if "/authorize?" in line:
                process.stdin.write(answer(self.server.idp.browse(line.strip(), email)) + "\n")
                break
        process.stdin.close()
        said += process.stderr.read()
        stdout = process.stdout.read()
        return subprocess.CompletedProcess(process.args, process.wait(timeout=60), stdout, said)

    def at_a_terminal(self, *args: str, **env: str) -> Terminal:
        """Start ``parcel`` on a terminal of its own."""
        return Terminal([str(self.binary), *args], {**self.env(None), **env}, self.home)

    def credentials(self) -> list[Path]:
        return sorted((self.home / ".config" / "parcel" / "credentials").glob("*.json"))

    def json(self, *args: str, token: str | None = None, cwd: Path | None = None):
        return json.loads(self.run(*args, "--json", token=token, cwd=cwd).stdout)


@pytest.fixture
def cli(server: Server, tmp_path: Path) -> Cli:
    home = tmp_path / "home"
    home.mkdir()
    return Cli(server=server, home=home)


def _git(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["git", "-C", str(ROOT), *args], capture_output=True, text=True, check=False)


@functools.cache
def legacy_cli_bin(tag: str) -> Path:
    """The `parcel` CLI as released at ``tag``, at ``target/legacy-cli/<tag>/``
    and reused while it was built from the tag's commit (recorded next to the
    binary: the version string can't tell, since the workspace may report the
    same one). Every tag is built in the one git worktree
    ``target/legacy-cli/src`` into ``target/legacy-cli/target``, so the
    dependencies the releases share are compiled once."""
    resolved = _git("rev-parse", "--verify", "--quiet", f"{tag}^{{commit}}")
    if resolved.returncode != 0:
        pytest.fail(
            f"tag {tag} is not in this clone (the legacy-CLI test builds it).\n"
            "  run: git fetch --tags   (CI checks out with fetch-depth: 0)",
            pytrace=False,
        )
    commit = resolved.stdout.strip()
    kept = LEGACY_CLI_DIR / tag / "parcel"
    stamp = kept.with_name("parcel.built-from")
    if kept.exists() and stamp.exists() and stamp.read_text().strip() == commit:
        return kept
    # Cargo would keep a binary it didn't build (it fingerprints sources, not
    # its outputs), so drop whatever is there before building.
    binary = LEGACY_CLI_DIR / "target" / "debug" / "parcel"
    stamp.unlink(missing_ok=True)
    binary.unlink(missing_ok=True)
    source = LEGACY_CLI_DIR / "src"
    if not _is_worktree(source):
        # CI's cache restores target/ (this directory included) into a fresh
        # clone that has no worktree registered for it: start over.
        if source.is_symlink():
            source.unlink()
        else:
            shutil.rmtree(source, ignore_errors=True)
        _git("worktree", "prune")
        added = _git("worktree", "add", "--force", "--detach", str(source), commit)
        if added.returncode != 0:
            pytest.fail(f"git worktree add failed:\n{added.stderr}", pytrace=False)
    else:
        # An existing worktree may be at another commit (or edited): put it
        # back at the tag's.
        checkout = subprocess.run(
            ["git", "-C", str(source), "checkout", "--force", "--detach", commit],
            capture_output=True, text=True, check=False,
        )
        if checkout.returncode != 0:
            pytest.fail(f"git checkout of {commit} failed:\n{checkout.stderr}", pytrace=False)
    # Run from the repo root (mise's toolchain, already trusted there) with
    # the tag's own manifest and lock file.
    cargo = ["mise", "exec", "--", "cargo"] if shutil.which("mise") else ["cargo"]
    env = {**os.environ, "CARGO_TARGET_DIR": str(LEGACY_CLI_DIR / "target")}
    subprocess.run(
        [
            *cargo, "build", "--locked", "-p", "parcel-cli",
            "--manifest-path", str(source / "Cargo.toml"),
        ],
        cwd=ROOT,
        env=env,
        check=True,
    )
    assert binary.exists(), binary
    kept.parent.mkdir(exist_ok=True)
    shutil.copy2(binary, kept)
    stamp.write_text(commit + "\n")
    return kept


def _is_worktree(path: Path) -> bool:
    """Whether `path` is the top of a git worktree this clone knows about."""
    # Never a link (it could lead back to ROOT, where the fixture's forced
    # checkout would discard the developer's changes).
    if path.is_symlink() or not (path / "Cargo.toml").exists():
        return False
    def rev_parse(where: Path, *args: str) -> Path | None:
        out = subprocess.run(
            ["git", "-C", str(where), "rev-parse", "--path-format=absolute", *args],
            capture_output=True, text=True, check=False,
        )
        return Path(out.stdout.strip()).resolve() if out.returncode == 0 else None

    # The top of a work tree, and one sharing ROOT's repository (a standalone
    # clone left in the cache is a work tree too, of another repository).
    return rev_parse(path, "--show-toplevel") == path.resolve() and rev_parse(
        path, "--git-common-dir"
    ) == rev_parse(ROOT, "--git-common-dir")


@pytest.fixture
def legacy_cli(request: pytest.FixtureRequest, server: Server, tmp_path: Path) -> Cli:
    """The CLI released at the test's ``legacy_cli`` parameter, with stand-in
    browser openers first on PATH so `parcel open` prints its URL without
    launching anything."""
    home = tmp_path / "legacy-home"
    home.mkdir()
    bin_dir = tmp_path / "no-browser"
    stand_in_openers(bin_dir)
    return Cli(server=server, home=home, binary=legacy_cli_bin(request.param), bin_dir=bin_dir)
