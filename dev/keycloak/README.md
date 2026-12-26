# Local Keycloak (a second sign-in provider)

For trying Parcel with more than one OIDC provider. Not used by the test
suites, which mock providers.

```bash
docker compose --profile keycloak up -d keycloak   # http://localhost:4448 (admin / localdev)
```

The `parcel` realm is imported from `parcel-realm.json` on first start: a
confidential client `parcel` (PKCE required) for the web app, a public client
`parcel-cli` for `parcel login`, and these users (password =
username):

| User | Email | Why |
|---|---|---|
| alice, bruno | `@eu.example.com`, verified | sign in normally |
| mallory | `@eu.example.com`, **not** verified | refused (`error=unverified`) |
| olga | `@elsewhere.example`, verified | refused when the provider is limited to `eu.example.com` (`error=domain`) |

Then, alongside slauth, in `.env`:

```bash
AUTH_PROVIDERS=slauth,keycloak
AUTH_SLAUTH_LABEL="Stride Labs"
AUTH_KEYCLOAK_ISSUER=http://localhost:4448/realms/parcel
AUTH_KEYCLOAK_CLIENT_ID=parcel
AUTH_KEYCLOAK_CLIENT_SECRET=parcel-local-keycloak-secret
AUTH_KEYCLOAK_LABEL="EU office (Keycloak)"
AUTH_KEYCLOAK_ALLOWED_DOMAINS=eu.example.com
```

For the command line, add:

```bash
AUTH_KEYCLOAK_CLI_CLIENT_ID=parcel-cli
AUTH_KEYCLOAK_CLI_AUDIENCE=parcel-api
```

then, with `AUTH_SLAUTH_CLI_*` set too, `parcel login` needs to be told which:

```bash
parcel login --server https://parcel.local.stridelabs.ai --provider keycloak
```

What the realm sets for `parcel-cli`, and what a real realm needs as well:

- a public client with the standard flow, PKCE S256, the redirect
  `http://127.0.0.1/callback` (any port matches), and the device grant;
- access tokens typed `at+jwt` (the client attribute
  `access.token.header.type.rfc9068`). Parcel refuses any other. **Keycloak 26.8.4
  is the version tried**; 26.1.4 has no such setting, so its tokens are refused;
- an audience mapper putting `parcel-api` in the access token;
- the client scopes `parcel:read` and `parcel:write`, optional on this client and
  in the token's `scope`, beside `offline_access`;
- people need the realm role `offline_access`. Keycloak gives it to users it
  creates; imported ones have it only if the import says so.

A realm import that lists `clientScopes` replaces Keycloak's built-in ones, which
is why the file declares the few it uses. Keycloak ignores the `resource`
parameter, so sign in only to servers you trust.

(`http://` issuers are accepted only with `APP_ENV=development`, and only on this
machine: `localhost` or a loopback address.) The realm has both of Parcel's
callback addresses: `/auth/callback`, for Keycloak listed first or alone, and
`/auth/callback/keycloak`, for Keycloak after another provider, as above. Realm
changes in the JSON apply only to a fresh container:
`docker compose rm -sf keycloak` first.
