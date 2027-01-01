# Deploying parcel (Cloud Run + Neon + GCS)

> Status: **production is live** (since 2026-10-16) at
> `parcel.stridelabs.ai` / `parcelcontent.stridelabs.ai`, on the fleet's GCP
> conventions (project `projects-413401`, `us-central1`, Artifact Registry
> `stridelabs`, per-env runtime service accounts, `{env}-parcel-{purpose}`
> secrets). There is **no staging** for now: `env.staging` is prepared, but
> none of its resources exist.

## Shape

One Cloud Run service per environment answers **two domains**:

| Env | App (SPA + API) | Content (sandboxed user files) |
|---|---|---|
| staging | `parcel-staging.stridelabs.ai` | `parcelcontent-staging.stridelabs.ai` |
| production | `parcel.stridelabs.ai` | `parcelcontent.stridelabs.ai` |

The server routes by `Host` (`PARCEL_CONTENT_ORIGIN`). Content responses carry
`Content-Security-Policy: sandbox …`, which gives them an opaque origin, so the
content domain can be a sibling subdomain without being able to touch
`*.stridelabs.ai` cookies. A separate registrable domain (e.g.
`stridelabsusercontent.com`) would add defence in depth and is a one-line
change to `CONTENT_DOMAIN`.

The web app's pages carry `Cross-Origin-Opener-Policy: same-origin-allow-popups`, so
that no other site keeps hold of a window with Parcel in it. Browsers enforce it only
in a secure context: an install at a plain `http://` address that isn't loopback runs
without that protection. A page that a browser has from before the header was
released isn't protected at once either: CHANGELOG.md, at the header's entry, says
until when.

## One-time setup (per environment)

Shown for production; substitute `staging` / `parcel-staging` names.

1. **Runtime service account** — no project-level roles.
   ```bash
   gcloud iam service-accounts create parcel-prod --project projects-413401
   ```
2. **Bucket** — private, uniform access, the runtime SA as object admin. The
   server authenticates through the metadata server, so no key file.
   ```bash
   gcloud storage buckets create gs://parcel-prod-blobs --location us-central1 \
     --uniform-bucket-level-access --public-access-prevention
   gcloud storage buckets add-iam-policy-binding gs://parcel-prod-blobs \
     --member serviceAccount:parcel-prod@projects-413401.iam.gserviceaccount.com \
     --role roles/storage.objectAdmin
   ```
3. **Neon** — keep both the pooled URL (service) and the direct URL (migrate
   job: the same host without `-pooler`). Production uses database `neondb` in
   `aws-us-east-2`. Store them with `sslmode=verify-full` and **without**
   Neon's `channel_binding=require`: sqlx can't do channel binding, so the
   server refuses to start on a URL carrying it (the error names the
   parameter, never the URL), and with `sslmode=require` sqlx encrypts
   without checking the certificate. Neon's certificates are publicly
   trusted, so `verify-full` works with the bundled roots. `migrate` (and
   `serve` with `RUN_MIGRATIONS`) refuses the pooled URL (any host label
   ending in `-pooler`). The URL takes libpq's canonical parameter names only
   (`sslmode`, `sslrootcert`, `application_name`, `options`, …; not sqlx's
   aliases such as `ssl-mode`), and the password must be in the URL: there is
   no `.pgpass` fallback.
4. **Secrets** — each with its own accessor binding (never project-wide):
   ```bash
   for s in database-url database-url-direct content-signing-key; do
     gcloud secrets create prod-parcel-$s --replication-policy automatic
     gcloud secrets add-iam-policy-binding prod-parcel-$s \
       --member serviceAccount:parcel-prod@projects-413401.iam.gserviceaccount.com \
       --role roles/secretmanager.secretAccessor
   done
   printf %s "$POOLED_URL"  | gcloud secrets versions add prod-parcel-database-url --data-file=-
   printf %s "$DIRECT_URL"  | gcloud secrets versions add prod-parcel-database-url-direct --data-file=-
   openssl rand -hex 32 | tr -d '\n' | gcloud secrets versions add prod-parcel-content-signing-key --data-file=-
   ```
   Rotating the signing key invalidates outstanding content links (≤ 12 h old);
   viewers just reload.
5. **Domains** — map both to the service, then add DNS-only (grey-cloud)
   Cloudflare CNAMEs to `ghs.googlehosted.com`:
   ```bash
   gcloud beta run domain-mappings create --service parcel --domain parcel.stridelabs.ai --region us-central1
   gcloud beta run domain-mappings create --service parcel --domain parcelcontent.stridelabs.ai --region us-central1
   ```
6. **Keep capability URLs out of Cloud Run's request log.** The server
   redacts `/v/<token>` (files) and `/d/<token>` (page data) in its own logs,
   but Cloud Run's platform request log records every full URL, and a content
   URL is a bearer capability until it expires. Exclude those requests from
   the `_Default` sink (and any other sink that exports logs):
   ```bash
   gcloud logging sinks update _Default --project projects-413401 \
     --add-exclusion='name=parcel-content-capabilities,filter=resource.type="cloud_run_revision" AND resource.labels.service_name=~"^parcel" AND (httpRequest.requestUrl:"/v/" OR httpRequest.requestUrl:"/d/")'
   ```
7. **Sign-in provider** — register parcel with each OIDC provider it uses
   before the first sign-in in that environment (see
   [Sign-in providers](#sign-in-providers-okta-keycloak-) below). Give people
   access to parcel at the provider; parcel then applies its own checks (the
   provider's `AUTH_<ID>_ALLOWED_DOMAINS`, a disabled user).

## Sign-in providers (Okta, Keycloak, …)

Parcel signs people in server-side through any OIDC provider, several at
once (e.g. one office on Okta, another on Keycloak). Each provider needs a
client registered on its side and `AUTH_<ID>_*` here; the full list of
variables is in `.env.example` and PLAN.md ("Sign-in providers and
sharing").

At the provider, register a **web application** (confidential client,
authorization code flow; PKCE is used either way):

- sign-in redirect URI: `https://<app domain>/auth/callback` at the **first**
  provider in `AUTH_PROVIDERS`, `https://<app domain>/auth/callback/<id>` at each
  further one (`<id>` as in `AUTH_PROVIDERS`). One address for all would let one
  provider have another's code sent to itself. Changing which provider is first
  changes these addresses: register the new ones before that deploy
- post-logout redirect URI `https://<app domain>/` — only needed with
  `AUTH_<ID>_PROVIDER_LOGOUT=true`
- scopes `openid email profile`; the ID token (or `userinfo`) must carry
  `email`, marked `email_verified`, unless you set `AUTH_<ID>_TRUST_EMAIL=true`
  for a provider whose emails are all admin-managed.
- ID tokens signed with RS256 (every provider offers it, and it is the usual
  default)
- to authenticate Parcel, a client secret, or a key (`AUTH_<ID>_CLIENT_KEY`)
  where the provider accepts an assertion whose audience is its **issuer**. Okta
  wants its token address there, so Okta needs a client secret.

| Provider | Issuer (`AUTH_<ID>_ISSUER`) | Notes |
|---|---|---|
| Okta | `https://<org>.okta.com` (org server; a custom server like `…/oauth2/default` works too) | App integration → OIDC → Web Application, with a client secret. Assign it to the people or groups who may sign in. |
| Keycloak | `https://<host>/realms/<realm>` | Client authentication on, standard flow, PKCE method S256. `dev/keycloak/` has a local example. |
| slauth | `https://auth….stridelabs.ai` | The `parcel` client, public for now; no secret. Parcel can sign its code exchange ([The slauth client key](#the-slauth-client-key)), which slauth will come to require. `AUTH_SLAUTH_RESOURCE` (RFC 8707) names Parcel's API: `https://<app domain>/api`, exactly as slauth's `apps.yaml` has it for that environment (`cloud-run-service.yaml` derives it from `APP_DOMAIN`). A value slauth doesn't know is a raw JSON 400 `invalid_target` at sign-in, and an older slauth than v2026.12.15.2 refuses any. Leave `AUTH_<ID>_RESOURCE` unset for other providers. |

Then, for example (Okta gets `/auth/callback`, Keycloak
`/auth/callback/keycloak`):

```bash
AUTH_PROVIDERS=okta,keycloak
AUTH_OKTA_ISSUER=https://acme.okta.com
AUTH_OKTA_CLIENT_ID=0oa…
AUTH_OKTA_LABEL="Acme US (Okta)"
AUTH_OKTA_ALLOWED_DOMAINS=acme.com
AUTH_KEYCLOAK_ISSUER=https://sso.acme.eu/realms/acme
AUTH_KEYCLOAK_CLIENT_ID=parcel
AUTH_KEYCLOAK_LABEL="Acme EU (Keycloak)"
AUTH_KEYCLOAK_ALLOWED_DOMAINS=acme.eu
PARCEL_ALLOW_PUBLIC=false          # work setups: no anonymous links
```

Client secrets go in Secret Manager (`${ENV}-parcel-auth-<id>-client-secret`)
and reach the service as `AUTH_<ID>_CLIENT_SECRET` through `secretKeyRef`,
like `DATABASE_URL`. A person who signs in through two providers with the
same email is one Parcel user. Removing someone at the provider ends their
access when their session lapses (`PARCEL_SESSION_TTL_SECS`, default 7 days;
shorten it for work setups), and ends their command-line login when its access
token does (minutes). To cut someone off at once:
`UPDATE users SET disabled_at = now() WHERE lower(email) = '…';`.

## Command-line sign-in

`parcel login` signs people in at the provider, with a second client there, and
the API takes that client's access tokens (PLAN.md, "A command line's access
tokens"). Per provider:

| Setting | Value |
|---|---|
| `AUTH_<ID>_CLI_CLIENT_ID` | the command line's own public client. Production: `parcel-cli` |
| `AUTH_<ID>_CLI_AUDIENCE` | the `aud` of its access tokens. Production: `parcel` |
| `AUTH_<ID>_CLI_SCOPES` | default `openid offline_access email profile parcel:read parcel:write` |
| `AUTH_<ID>_CLI_REVOKES_ONE` | default `true` for `slauth`, else `false` |

The first two turn it on, together. `cloud-run-service.yaml` sets them for
slauth and `prox.yaml` for the local stack; unsetting both turns it off, and
then no command line can sign in at slauth.

At the provider the client is public, with the authorization code flow and PKCE,
the redirect `http://127.0.0.1/callback` (on any port), refresh tokens, access
tokens typed `at+jwt` for the audience above, and the scopes `parcel:read` and
`parcel:write`. The device grant is used when offered. slauth registers
`parcel-cli` (from `v2026.12.26` in production; a local slauth needs it too).
Keycloak needs a version that can type its access tokens `at+jwt`
(26.8.4 tried; [dev/keycloak](../dev/keycloak/README.md)). Okta has not been
tried.

**The server refuses to start**, naming the setting, when:

- one of `_CLI_CLIENT_ID` and `_CLI_AUDIENCE` is set without the other;
- any `_CLI_*` is set with `AUTH_MODE=dev`;
- the command line's client is the web app's, or two providers with a command
  line share an issuer;
- the audience is `<app origin>/mcp`;
- the client id has a space or a character outside ASCII;
- `_CLI_SCOPES` lacks `openid` or `parcel:read` (`parcel login` checks the
  account with it);
- `AUTH_<ID>_RESOURCE` is at another address than `PARCEL_APP_ORIGIN`: the
  command line would refuse to sign in.

A provider with none of this set keeps the web-only rules.

### Release order

1. The provider has the client (slauth: it does).
2. The server release that sets the two settings. It takes a command line's
   tokens and `pcl_` tokens both, so released CLIs keep working. Its production
   smoke counts only if the report lists `signin.cli`.
3. Then the CLI release (parcel 0.3.0: Homebrew, apt, pacman, both plugins), and
   on each machine an upgrade and `parcel login`.

The server release after that ends `pcl_` tokens (below).

### The release that ends `pcl_` tokens

It is `v2026.12.27.2`, in production since 2026-12-27. There it went out by the
owner's decision without waiting for the steps below; they are for any other server.

It takes no `pcl_` token any more, so deploying it ends every one of them. An older
command line is told to update, and a new one with such a token in `PARCEL_TOKEN` to
unset it (both exit 3); any other program that sends one gets a 401. A `pcl_`
token at `/mcp` gets the usual 401, and the connector has to sign in. Signing in
with the new command line isn't proof that nothing else holds one, so before the
deploy, in this order:

1. On every machine, unset `PARCEL_TOKEN` first where it holds a `pcl_` token: it goes
   before the saved login, and the checks after `parcel login` could pass using only
   that token. Then, with the new command line (0.3.0 or later): `parcel login`,
   `parcel whoami`, a publish, an update of that parcel, and one command more than
   15 minutes later, which renews the login for the first time.
2. Note the time when the last machine has done that.
3. Only then look in the log, from that time on, for `old token used`. The release
   before writes it, with the token's id and the caller's user agent, each time one
   is used:

   ```bash
   gcloud logging read 'resource.type=cloud_run_revision AND resource.labels.service_name=parcel AND "old token used" AND timestamp>="2026-01-31T18:00:00Z"' \
     --project projects-413401
   ```

   Put your time (UTC) in the place of that one. Set no `--limit`: the newest lines
   come first, so it would hide the oldest. A job that hasn't run since then doesn't
   show up: move the ones you know of by hand.
4. That release's own smoke uses one (user agent `slsmoke/…`), so those lines are
   expected. Any other is a machine, a script or a person still to move. Decide
   about each before you deploy.

A provider without a command-line client leaves its people with no command line;
with no such provider at all, the server says so in a warning as it starts.

Rolling back to the release before brings the old tokens back, until the server has had
migration 0010, which drops their tables ("Going back", next).

### Going back

**Production goes back to `parcel-00016-hvb` (`v2026.12.27.2`), and no further.** The
release after it drops the tables of the old tokens and logins (migration 0010). That
can't be undone, and nothing brings an old command line back: on an older release a
`pcl_` token and an old `parcel login` are then a server error, and garbage collection
fails. `v2026.12.27.2` doesn't use the tables and has been run without them. The way
back to it holds until the first of these:

- **the key that revision signs its code exchange with goes:** slauth requires the
  signature and no longer accepts the public half, or the secret's version is disabled
  ([rotation](#rotating-the-slauth-client-key), step 5);
- **the revision itself is deleted** at Cloud Run. Deploying its tag again is not the
  same: its migrate job refuses a database that has had 0010
  ([Rollback](#rollback)).

No deployment record names this revision, so name it by hand. After a later deploy,
going back to it also undoes what that deploy brought. When only the command line is
at fault, a fixed 0.3.1 is the way, not this.

**Any other server:** before the deploy that brings 0010, both the release that serves
and the one it would go back to have to be `v2026.12.27.2` or later.

In general:

- **The server:** move traffic to the previous revision ([Rollback](#rollback)).
  Web sessions keep working. If that release is from before the command-line
  sign-in, a CLI that signed in the new way is refused (exit 3) until the server is
  forward again, and keeps its login; meanwhile the older CLI
  works, after its own `parcel login` if 0.3.0 has signed in on that machine (not once
  the database has had migration 0010).
  Unsetting the two `AUTH_SLAUTH_CLI_*` settings is a narrower way back only on a
  release that still takes `pcl_` tokens: on a later one, people who sign in at
  slauth then have no command line.
- **The CLI:** install the older version again and run its `parcel login`. This
  works only while the server still takes `pcl_` tokens.

### ML-DSA-44 access tokens from slauth

slauth can sign its access tokens with ML-DSA-44, a post-quantum signature, in the
place of RS256. Parcel takes both kinds, at the API and at `/mcp`, from
`v2026.12.27.2` on; there is no setting. So:

- slauth must not switch Parcel's tokens to ML-DSA-44 before that release is in
  production **and has settled**: people have signed in with the new command line
  there, their logins have been renewed, and nobody needs the way back to
  `v2026.12.27` any more. All of that holds since `v2026.12.27.3`. It also waits for the
  release after that one in production: before it, a published key that can't verify is
  a 401 at `/mcp`, which sends every connector back through sign-in, and not a 503;
- once it has, Parcel must not go back to a release before it, which would refuse
  the command lines and MCP connections. First slauth has to switch back, for the
  API and for `/mcp`, and then the last ML-DSA-44 token has to run out: wait an
  access token's lifetime at slauth, and five minutes more.

Only the provider with the id `slauth` may send them; every other one, slauth
under another id included, is held to RS256. ID tokens stay RS256, so signing in
on the web doesn't change. Such an access token is about 4 KiB: a proxy in front
of Parcel has to allow a request header of that size.

### The slauth client key

With `AUTH_SLAUTH_CLIENT_KEY` set, Parcel signs its code exchange at slauth
(`private_key_jwt`). Unset, it doesn't. slauth ignores the signature while it
registers `parcel` as a public client; once a slauth release registers it as
confidential, **a Parcel that doesn't sign can't sign anyone in** (existing
sessions, command-line logins and MCP connections keep working). So the order is:
this key in place and deployed, then slauth's release. From then on, no
rollback may go to a revision without the key.

Production's secret and binding exist, and `cloud-run-service.yaml` names the
secret: Parcel has signed since `v2026.12.25`. It reads the numbered version that
`SLAUTH_CLIENT_KEY_VERSION` gives in `deploy/env.<environment>`, never `latest`.
Production's is version 1, whose public JWK has the `kid`
`AA11QEQAItby-9mQDvuVpvpVq9RjaxtkFEyllGqA90Q`. Staging has no secret, and needs
its own before a first deploy there; its number is already 1, the first version
a new secret gets. How it is set up in an environment (these
commands are production's):

1. In a slauth checkout, make a key. It prints the public JWK, with its `kid`:
   ```bash
   scripts/admin-cli.sh client-key new --alg ed25519 --out <absolute path outside any repo>
   ```
2. Store it, let the runtime account read it, and delete the local file:
   ```bash
   gcloud secrets create prod-parcel-slauth-client-key --project projects-413401 \
     --replication-policy automatic --data-file=<that path>
   gcloud secrets add-iam-policy-binding prod-parcel-slauth-client-key --project projects-413401 \
     --member serviceAccount:parcel-prod@projects-413401.iam.gserviceaccount.com \
     --role roles/secretmanager.secretAccessor
   rm <that path>
   ```
3. **Only then** deploy: Cloud Run fails the deploy if the secret is missing or
   unreadable.
4. After the deploy, compare the boot log's `kid` ("code exchange is signed") with
   the JWK's. slauth reports a wrong key only once it requires the signature.
5. Give slauth the public JWK, with the local one (`dev/slauth/README.md`).

If sign-in then fails with `invalid_client` in Parcel's log, the line says what
to check. The migrate job needs none of this.

#### Rotating the slauth client key

A new secret version changes nothing by itself: the serving revision keeps the
version it was deployed with. Moving to it is a reviewed change of the number,
then a deploy. In this order (slauth's side is in its
[`docs/app-port-guide.md`](https://github.com/stridelabs-ai/slauth/blob/main/docs/app-port-guide.md),
section 13):

1. Make a new key, as in step 1 above. A slauth release then lists its public
   JWK **beside** the old one.
2. Add it as a new version, and delete the local file. The command prints the
   version's number:
   ```bash
   gcloud secrets versions add prod-parcel-slauth-client-key --project projects-413401 \
     --data-file=<that path>
   rm <that path>
   ```
3. Once that slauth release is serving, change `SLAUTH_CLIENT_KEY_VERSION` in
   `deploy/env.production`, and the version and `kid` above, in one PR. Merge it
   and deploy. Don't merge it earlier: every deploy reads `main`.
4. Compare the boot log's `kid` with the new JWK's, and sign in once.
5. When nothing signs with the old key any more, a slauth release removes its
   public JWK. Only then disable the old version.

Until step 5, a rollback to the previous revision brings back the old key, and it
works. After step 5, no rollback may go to a revision that uses the old version.

## Parcels in another app

An app on the same site can show parcels inside its own pages, to people signed in
to Parcel in that browser (PLAN.md, "Parcels in other apps' frames").
`PARCEL_EMBED_ORIGINS` names each by its exact origin, separated by commas. Unset,
no other app can, and `/embed` doesn't exist. The server doesn't start with an
entry that isn't an exact origin. Spaces around an entry are fine; a tab, a line
end or a non-breaking space beside one is not. **Two values name nobody without a
word of complaint**: one of blanks alone, which counts as unset like every
variable's, and one of commas alone. The line `starting parcel` in the log (at
`info`) has the list that is in force (`embed_origins`).

**Before naming an app**, be sure that everything on its origin is its own. Other
people's files served from there, `srcdoc` documents and frames with
`allow-same-origin` all count as the app. And its host name has to be the app's
already, or not exist: whoever answers there is the app.

What the app does:

- Frame `<parcel>/embed` and then the parcel's own path and query
  (`/embed/p/<id>`, `/embed/@<handle>/<slug>?page=…`), with
  `referrerpolicy="origin"` and
  `sandbox="allow-scripts allow-forms allow-popups allow-popups-to-escape-sandbox
  allow-modals allow-downloads"`, never `allow-same-origin`. Without the two popup
  words links in the frame go nowhere.
- Allow **both** Parcel hosts in its `frame-src`: the address leads on to the
  content host.
- Have a plain link to the parcel beside the frame. Parcel doesn't tell the app
  whether the parcel showed; somebody signed out sees a page that says so, with a
  link.
- Treat any message from the frame as a stranger's.
- Send `frame-ancestors 'none'` (or only itself) on its own pages, so that nobody
  can use one of them to ask for a parcel.

What the app can do: show any parcel whose address it knows to a person who may
see it, cover it, and send it messages. It can't read it, but it can work out
whether that person can open that address, and so which versions and pages there
are, from how long the frame takes, the frames inside it and the messages it sends.
A parcel that does what any message says can be made to give away its content, its
data and its own link, or to change its owner's data, so a page that listens to
`message` events should check `event.origin`. That is good advice in Parcel's own
viewer too.

An app on **another site** can be named, but a browser sends it no session: it can
show public parcels only.

**To switch an app off**, take its name off and deploy, or roll back; do it before
its host name goes to somebody else. That ends new links and stops the frame for
every answer from then on. It doesn't reach a page that is open already, a link
that was handed out (it works until it ends, 12 hours by default), or a copy in a
browser's cache (an hour at most). A new `PARCEL_CONTENT_SIGNING_KEY` ends every
link at once where the new revision answers, and signs everybody out.

## MCP server

`PARCEL_MCP_ENABLED=true` (set in `cloud-run-service.yaml`) serves MCP at
`https://${APP_DOMAIN}/mcp`, for agents signing in through
`PARCEL_MCP_PROVIDER` (default `slauth`). That provider must know the
resource: slauth's `apps.yaml` lists `https://parcel.stridelabs.ai/mcp` under
parcel's `mcp_resources` and registers the `parcel-claude` and
`parcel-claude-code` connectors, so a slauth release carries any change to
them. parcel accepts only access tokens typed `at+jwt` (RFC 9068), which
slauth issues from v2026.12.15: slauth can't roll back below that release
while this parcel runs. Nothing else to provision: the keys are the provider's JWKS
(`<issuer>/.well-known/jwks.json`, or `PARCEL_MCP_JWKS_URL`). Connecting
assistants: the README's "Connect Claude". A disabled user, or one whose
domain the provider no longer allows, is refused on the next call; people
disconnect an assistant from slauth's connected apps.

## CI and deploys

GitHub Actions reach GCP through Workload Identity Federation (the tapper
pattern), no key files:

- pool `github-pool`, provider `github-provider` (only `charliek/*` repos)
- CI account `parcel-ci-prod`: `roles/iam.workloadIdentityUser` for
  `charliek/parcel` only; `roles/artifactregistry.writer` on the `stridelabs`
  repository; `roles/run.admin` (project, as `tapper-ci-prod`);
  `roles/iam.serviceAccountUser` on `parcel-prod`
- repo variables `GCP_WIF_PROVIDER`, `GCP_CI_SA`, `GCP_PROJECT_ID`

Each release:

```bash
/deploy:build          # CHANGELOG entry + date tag vYYYY.MM.DD → release.yml builds + pushes the image
/deploy_app v2026.10.16  # .claude/commands/deploy_app.md → deploy.yml (migrate job, then the service)
```

**The first release with `/embed`** has two more steps, since `EMBED_SINCE` in
`scripts/smoke.py` was a guess when it was written:

1. Before its tag is made, set `EMBED_SINCE` to that tag. If the tag has to be
   another one after all, correct it before `/deploy_app`.
2. Read the smoke's report. It has to list `PASS anon.embed`; without that line the
   deploy isn't verified, whatever the result says.

`/deploy_app` also runs the smoke before and after the deploy (see
[Smoke](#smoke)), so a deploy counts as verified by the smoke, not by
`deploy.sh`'s probes alone.

`deploy.sh` (which `deploy.yml` runs) resolves the tag to a digest, runs
`parcel-server migrate` as a Cloud Run job, replaces the service from
`cloud-run-service.yaml` (`RUN_MIGRATIONS=false` there), grants `allUsers`
invoker, and probes both domains (a first check, not the verification). By
hand, with your own gcloud login: `make image-push TAG=…` then
`deploy/deploy.sh production <tag>`. The tag must be a release tag
(`vYYYY.MM.DD` or `vYYYY.MM.DD.N`); `deploy.sh` refuses any other.

Full-text search (migration 0006) needs no deploy step of its own:
each parcel's page text is extracted after its next publish, and the server's
backfill loop fills in the rest a batch a minute. The service runs with CPU
throttling, so that loop only advances while the instance is serving requests
(the deploy's health probes were enough to index production's parcels on
v2026.10.25). To index everything at once, run `parcel-server reindex` as a
one-off Cloud Run job with the migrate job's settings plus `BLOB_BACKEND=gcs`
and `GCS_BUCKET`; it is safe to repeat:

```bash
gcloud run jobs deploy parcel-reindex --region us-central1 --image <image@digest> \
  --service-account parcel-prod@projects-413401.iam.gserviceaccount.com \
  --command parcel-server --args reindex --max-retries 0 --task-timeout 1h \
  --set-env-vars APP_ENV=production,LOG_FORMAT=cloud,PARCEL_APP_ORIGIN=https://parcel.stridelabs.ai,PARCEL_CONTENT_ORIGIN=https://parcelcontent.stridelabs.ai,BLOB_BACKEND=gcs,GCS_BUCKET=parcel-prod-blobs \
  --set-secrets DATABASE_URL=prod-parcel-database-url-direct:latest,PARCEL_CONTENT_SIGNING_KEY=prod-parcel-content-signing-key:latest \
  --execute-now --wait \
  && gcloud run jobs delete parcel-reindex --region us-central1 --quiet
```

The task timeout is generous (the default is 10 minutes); a reindex cut short
just leaves the rest to the backfill, and re-running continues it. A failed
run keeps the job for its logs.

## Smoke

`scripts/smoke.py <local|production> --tag <tag>` is parcel's post-deploy
smoke, on the vendored kit (`scripts/slsmoke.py`). It is part of
`/deploy_app`; no workflow runs it. The convention is
[stridelabs-ai/slauth `docs/smoke-convention.md`](https://github.com/stridelabs-ai/slauth/blob/main/docs/smoke-convention.md).

Tiers: build, health, anon, signin (parcel's own `/auth/login`, and the command
line's client `parcel-cli`), mcp (the connector `parcel-claude-code`), write,
logs. `signin.cli` signs the smoke user in as
`parcel-cli`, asks `/api/v1/me` and revokes; in production two controls check
that this token is refused at `/mcp` and a connector's at the API. They are left
out on a tag older than `CLI_SINCE`. `anon.embed` (production, from
`EMBED_SINCE`) checks that exactly Parcel and Falconer may show a parcel in a
frame: change it with `EMBED_ORIGINS` in `deploy/env.production`. From the same
release `write.page` requires the same two of the page itself and shows it as
Falconer's frame; before it, it is NOTRUN if the page names another app, because
then `EMBED_SINCE` is too late. The local smoke needs a local slauth that has
`parcel-cli`.
The write tier publishes a private one-file page titled `smoke-<run id>`,
fetches it from the content origin, adds a version, shows it as the frame of
another app (Falconer in production, locally the first one named, if any), then
deletes it and confirms it is gone. Left behind: at most two content-addressed
blobs, until GC collects them. A run also deletes the smoke user's own stale `smoke-*`
pages (at most five, older than 15 minutes). On this machine it writes only its
state directory and, in `--setup`, `smoke-users.toml`.

**State** (deployment records, locks, incidents, summary JSON) is in
`~/.local/state/slsmoke/parcel/`, outside every checkout, so a worktree session
can use `--record`. A session sandboxed to its worktree needs write access to
that directory. `smoke-users.toml` stays in the main checkout.

Kits 1 to 5 kept the state in `.smoke/` of the main checkout. Kit 6 still reads
it, and finishes a deploy or an incident recorded there, but makes no new file in
it. parcel has no staging, so there is no staging pass to repeat: the local smoke
runs before every deploy. A kit 5 checkout doesn't see kit 6's files, locks
included: until every session of parcel has kit 6, don't run two of its deploys
or smokes at once, and don't go back to kit 5.

Until a release with `LOG_FORMAT=cloud` is deployed, parcel's own log lines
carry no `severity`, and `logs.errors` prints a `WARN` saying so: it sees only
platform and request errors. It doesn't fail the smoke.

**Production user** `smoke-parcel`, made by the owner only, by the
convention's "Making and keeping a user":

1. Mint a single-use invite code with `parcel:member` at slauth.
2. Generate a password and put it, with the email, in `smoke-users.toml` in
   the main checkout. Create the file first with
   `install -m 600 /dev/null smoke-users.toml` (the kit refuses any other
   mode).
3. Register in a private browser window.
4. `scripts/smoke.py production --setup`.
5. `envsecrets push`, in the main checkout.

The credential fields are `email`, `password` and `subject` (written by setup).
A `token` line from an earlier setup is unused and can be deleted by hand.
Agents never open the file; `.claude/settings.json` denies the Read and Edit
tools on it. A run on a tag older than the smoke's `adopted` release (`ADOPTED`
in `scripts/smoke.py`), after a rollback say, still signs in, so it needs `email`
and `password` there and is not a pass while slauth's login is down.

**Local** runs against the owner's prox stack and uses a `[local]` table in
the same file, made the same way against the local slauth (`SMOKE_EMAIL` and
`SMOKE_PASSWORD` may stand in for a missing one). For a stack not under prox these
override the local profile: `PARCEL_SMOKE_ISSUER`, `PARCEL_SMOKE_CONTENT_URL`,
`PARCEL_SMOKE_BACKEND_URL`, `PARCEL_SMOKE_SLAUTH_COOKIE`. A bare backend
(`--url`) needs the built SPA, since sign-in ends on `/`: `cd frontend && bun run build`,
then `PARCEL_STATIC_DIR=frontend/dist`. Locally the mcp tier
is left out (it needs an https app origin without a port) and first runs for
real in production. prox capture is per project: the kit posts the smoke
user's password to slauth's local login and parcel's cookies through parcel's
project. Capture must be off for both the parcel and the slauth projects
(`prox up -d --no-capture` in each, or `proxy.capture.enabled: false`).
Slauth's stack is the owner's to restart, so if either has capture on, say so
and let the owner decide.

**Containment** if the smoke user is compromised: parcel has no admin route
that disables a user, so the owner does it in the database. The steps are in
the header of `scripts/smoke.py`.

**Another deploy taking over.** `/deploy_app` names the revision its run made
and passes it as `--expect-revision <revision>` to `--deployed` and the smoke:
a second deploy during the smoke then ends the run as `SUPERSEDED` (exit 3),
with no incident. It also passes `--record-id <id>`, the id `--record` printed,
so a late command never closes a later deploy's record. Beside
`scripts/smoke.py production --abandon --record-id <id>`, which releases the
record of a deploy that never served, `scripts/smoke.py production
--superseded --record-id <id> --tag <tag> --expect-revision <revision>` closes
the record of one that served and was replaced before `--deployed`.

## Rollback

The rollback is a traffic move, to the revision the deployment record names:

```bash
gcloud run services update-traffic parcel --region us-central1 \
  --project projects-413401 --to-revisions=<revision>=100
```

The previous revision boots without a ledger check (`RUN_MIGRATIONS=false` in
`cloud-run-service.yaml`), and migrations are additive (CLAUDE.md), so it runs
on the newer schema. 0010 is not: see [Going back](#going-back).

**Not to a release that can't read slauth's tokens:** once slauth signs them with
ML-DSA-44, see [that section](#ml-dsa-44-access-tokens-from-slauth) first.

**A redeploy of an older tag is not a rollback.** `deploy.yml` runs that
tag's `parcel-server migrate` first, and sqlx refuses a ledger holding a
migration the older binary doesn't have (`db::migrate`, no `ignore_missing`),
so the deploy fails before the service changes, if a migration newer than that
tag has been applied. With identical migrations it would proceed and replace
the service, which is still not the recorded-revision rollback the kit tracks.

parcel is **not safe alone** until all of these hold:

- the release a rollback would return to (the one serving before the deploy)
  was built with `provenance: false` (`release.yml`), so its tag is the image
  Cloud Run runs. Earlier releases are image indexes: the kit never rolls back
  to one alone, and after a manual rollback to one `build.digest` is `NOTRUN`
  (the smoke exits 3);
- the kit can tell parcel's deploy runs apart by `deploy.yml`'s `run-name`
  (`Deploy — <environment> — <tag>`). Runs from before it are titled `Deploy`:
  until one titled run exists, or if an untitled run since the serving release
  failed, the kit can't tell and says no. An untitled run still active stops a
  rollback too, at the check just before it;
- `rehearsed["production"]` in `scripts/smoke.py` has the rehearsal's date
  (the owner's go). Rehearse once both the serving release and the one before
  it were built with `provenance: false`.

The kit also checks each deploy (migrations, history, failed runs; the
convention's "Safe alone"). Until it says yes, a production smoke `FAIL` means
alert, don't act.

**The database's plan limit is not rolled back**, even once parcel is safe
alone: the previous revision uses the same Neon database, which was at or near
its limit on 2026-12-24. When the production smoke fails and the server log for
that window shows `database error SQLSTATE 53000 (insufficient resources)` (a
plan quota) or `53100` (storage), and every `FAIL` is one the database can
explain, the deployer stops the incident's clock, reports, and waits for the
owner however long it takes. The two codes can mean other resource errors too,
so the report asks the owner to check Neon's console. Any `FAIL` without those
codes follows the normal rule. The steps are under "Database limit" in
`.claude/commands/deploy_app.md`.

A by-hand `make image-push` doesn't pass `--provenance=false`, so depending on
the local Docker it may push an index, with the same limit.
