# Changelog

## v0.3.1

`parcel` can say whether the agent skill it installed was edited or is out of date, and
can remove it. Apart from newer dependencies nothing else changes, and nobody has to
sign in again.

After the upgrade, run `parcel skill install` again wherever you installed the skill
with `parcel`, with the same options as before. That replaces the skill's files: if you
edited them, save your copy first.

### Added
- `parcel skill status` says what is installed, whether it was edited and whether this
  `parcel` ships other files. It changes nothing; `--json` gives the same as an object,
  with the commands that update and remove the copy. A copy that an older `parcel`
  wrote can't show an edit, and reads as "possibly edited" until the skill is installed
  again (#68).
- `parcel skill uninstall` removes the copy and the Claude link to it. An edited copy
  needs `--force`, and one that Parcel didn't write always stays (#68, #70, #72).

Both take `--project` for a checkout. See the
[reference](skills/parcel/references/cli.md#skill-status-and-uninstall).

### Maintenance
- Dependencies are up to date (#69).

## v2027.01.01

### Rollout notes
- Server only, no migration. The way back is to move traffic to `parcel-00017-t8k`
  (`v2026.12.27.3`).
- slauth should sign Parcel's tokens with ML-DSA-44 only once this is in production
  (deploy/README.md, "ML-DSA-44 access tokens from slauth").

### Fixed
- `/mcp` answers 503, not 401, when the sign-in provider publishes a key that can't
  verify, and asks for the keys again, as the API already did. A 401 would have sent
  every connector back through sign-in for the provider's fault (#66).

### Changed
- The log says why `/mcp` refused a token before checking it: it is a command line's,
  it names a command line that its issuer doesn't have, or it can't be read. What is
  refused, and the answer, stay the same (#65).
- Dependencies are up to date: tokio 1.55, rmcp 3.17, uuid 1.30, the web app's packages,
  and Bun 1.5.0 to build it. `/mcp` now also refuses a request that sends its
  `MCP-Protocol-Version` or `Mcp-Session-Id` header twice. Radix stays as it was: its
  newer tooltip breaks opening a comment on another page (#69, #71).

## v2026.12.27.3

### Rollout notes
- **This can't be undone.** Migration 0010 drops the two tables of Parcel's own API
  tokens and device login, which the server stopped using in v2026.12.27.2. What is
  lost is a record of dead tokens and logins: hashes, names and dates.
- **It ends the way back to `v2026.12.27` (`parcel-00015-q5x`) for good,** and with it
  the last way to make an old command line or a `pcl_` token work again.
- The way back is to move traffic to `parcel-00016-hvb` (`v2026.12.27.2`), and no
  further. That release has been run against a database without the tables. Going back
  has never been rehearsed in production (deploy/README.md, "Going back").
- Before deploying it anywhere, both the release that serves and the one it would go
  back to have to be v2026.12.27.2 or later. An older server fails without the tables.
- The migration needs the `users` table to itself for a moment. If it can't have it
  within 5 seconds, it changes nothing, the migrate job fails with `while executing
  migration 10: … SQLSTATE 55P03`, and the deploy stops before the service is touched:
  run it again.
- slauth may sign Parcel's tokens with ML-DSA-44 once this is in production
  (deploy/README.md, "ML-DSA-44 access tokens from slauth").

### Removed
- The tables `api_tokens` and `device_authorizations`.

## v2026.12.27.2

### Rollout notes
- **Every `parcel` command line older than 0.3.0 stops at this deploy for whatever
  needs a login,** `parcel login` included, until it is upgraded and `parcel login` is
  run on that machine. Reading public parcels fails too while it has an old token,
  since it sends the token along, and still works without one.
- The web app's Tokens page becomes the Account page. Reload open Parcel tabs.
- No migration.
- The way back is to move traffic to `parcel-00015-q5x` (`v2026.12.27`), and no
  further: `v2026.12.25` refuses the logins of 0.3.0. Old `pcl_` tokens then work
  again as they did, except those that ended meanwhile. It has never been rehearsed
  in production (deploy/README.md, "Rollback").
- slauth must not sign Parcel's tokens with ML-DSA-44 until this release has settled:
  after that, before Parcel goes back, slauth has to go back to RS256 for the API and
  for `/mcp`, and then an access token's lifetime and five minutes have to pass
  (deploy/README.md, "ML-DSA-44 access tokens from slauth").

**Upgrading a server to the release without `pcl_` tokens:** it takes none of the
API tokens Parcel made itself, and `parcel` before 0.3 can't sign in to it: it says to
update and stops with exit 3. `parcel` 0.3 with such a token in `PARCEL_TOKEN` says to
unset it, with exit 3 too. Any other program that sends one gets a 401, and a connector
that sent one to `/mcp` has to sign in. Before you deploy it:

- Run v2026.12.27, which has command-line sign-in, with `AUTH_<ID>_CLI_CLIENT_ID`
  and `AUTH_<ID>_CLI_AUDIENCE` set for each provider. The people of a provider
  without them have no command line afterwards. If no provider has them, the server
  warns as it starts.
- Have everybody update the command line and run `parcel login`, and take `pcl_`
  tokens out of `PARCEL_TOKEN`. `deploy/README.md` says how to find who still uses
  one.

`PARCEL_TOKEN_LOGIN_MAX_AGE_DAYS` is gone; one still set is ignored. There is no
migration: the tables of the old tokens and logins stay for now, unused. To go back,
deploy the release before again, and the old tokens work as they did (not once slauth
signs with ML-DSA-44, below). `parcel-server gc` no longer deletes expired device
logins, and its report has no `device_codes_purged`.

### Removed
- Parcel's own API tokens (`pcl_…`) and device login: the `/api/v1/tokens` and
  `/api/v1/cli/device/…` routes, and such a token as a credential at the API and at
  `/mcp`. `POST /api/v1/cli/device` stays, deprecated, and always answers 401 with
  advice to update. What other entries say about using, revoking or logging these
  tokens is about servers from before this.
- The web app's Tokens page, now the Account page (`/account`): who is signed in, and
  "Sign out everywhere". The device approval page is gone too; old links to it and to
  `/tokens` go to `/cli` and `/account`.
- The post-deploy smoke's check of a `pcl_` token (`pat.me`). A `token` left in
  `smoke-users.toml` is unused.

### Added
- Access tokens from the provider with the id `slauth` may be signed with ML-DSA-44 as
  well as RS256, at the API and at `/mcp`. slauth must not switch before this release
  is deployed, nor Parcel go back past it afterwards, unless slauth goes back first
  and its last ML-DSA-44 token has run out (`deploy/README.md`).

### Maintenance
- stridelabs-rust v0.15.0, which has the ML-DSA-44 check.

## v0.3.0

`parcel` signs in at the server's sign-in provider, no longer with an API token that
Parcel made.

**After the upgrade, run `parcel login` once on each machine. If `PARCEL_TOKEN` holds
an old `pcl_` token, unset it first,** and take it out of the shell's start file: it
would go on being sent instead of the new login. Until then a command that needs you
signed in stops with exit 3 and says so, because the token an older `parcel` saved is
no longer used.

- `parcel login` needs a server from v2026.12.27 on, with command-line sign-in set up.
- The first server release after v2026.12.27 takes no `pcl_` tokens: `parcel` before
  0.3 can't sign in to it.

### Added
- `parcel login` in the browser on this machine; with a short code to type into a
  browser anywhere (`--device`, where the provider offers it; over SSH it is chosen by
  itself); or by pasting back the address a browser elsewhere ended on
  (`--no-browser`). It shows the account and asks before using it (`--yes` doesn't
  ask), and `--provider` chooses among several.
- The login is kept fresh by every command that uses it, and any number of them can
  run at once. Don't copy it to another machine: using both copies can end both.

### Changes
- `parcel login`: Ctrl-C while it waits for a browser, a short code or an address, at
  "Use this account?" or while the server is asked stops it with exit 3. As after "n",
  the new sign-in is ended at the provider where that ends no other, and the login says
  so if it lives on. Ctrl-C once more, after a second, ends the command at once, with
  exit 130. When the provider's answer with the tokens is lost, or the password was
  given too long ago, the login says so and stops with exit 3 too.
- A `PARCEL_TOKEN` that can't be a token, with a space or a line break inside it, is
  refused with exit 3 before anything is sent.
- `parcel login --token` and `--with-token` are gone. `PARCEL_TOKEN` stays, for an
  access token from the provider: it is sent as it is, before any login, and never
  renewed. Such a token lasts minutes: an unattended job that needs more has to run on
  a machine where a person has run `parcel login`.
- `parcel login` without a terminal stops with exit 3, unless `--yes` comes with
  `--device` or `--no-browser`; a person still has to sign in.
- `parcel logout` ends the login at the provider and forgets it here. When it can't be
  ended there, it says so and still forgets it. An API token that an older `parcel`
  saved is removed but, unlike before, not revoked.
- The logins are in `credentials/` in the config directory, one file per profile and
  server. `parcel config show` has a `login` line in the place of `token`.
- A redirect is followed only within the server's own address, and a server address
  with a user name or password in it is refused.
- The skill for agents (`parcel skill install`) describes the new sign-in, and tells
  pages to check who sends them a message.

## v2026.12.27

### Rollout notes
- No migration.
- The frame setting goes live in production: `EMBED_ORIGINS` in
  `deploy/env.production` names `https://falconer.stridelabs.ai`, the one app
  besides Parcel that may show a parcel in a frame.
- Reload every Parcel tab that was open before the deploy.
- The way back is to move traffic to `parcel-00014-x69` (`v2026.12.25`). Doing
  so has never been rehearsed in production (deploy/README.md, "Rollback").

**Upgrading a Parcel with more than one sign-in provider:** each provider after
the first in `AUTH_PROVIDERS` now has a callback address of its own. Before
upgrading, register `https://<app domain>/auth/callback/<id>` at each of them,
beside the present address; the first keeps `/auth/callback`. Without it nobody
can sign in there. The same holds later when you change which provider is first.
With one provider nothing changes. Somebody who is in the middle of signing in at
a further provider during the upgrade starts again; nobody is signed out.

**Upgrading the command line: run `parcel login` once on each machine.** Until
then a command that needs you signed in stops with exit 3 and says so, unless
`PARCEL_TOKEN` is set: the API token an older `parcel` saved is no longer used.
The server has to offer the new sign-in first (below).

### Added
- Other apps can show parcels in a frame. `PARCEL_EMBED_ORIGINS` names them by
  their exact origins (https, or in development `http://` at `localhost` or
  `127.0.0.1`); unset, as it is after upgrading, nothing changes. A named app on the
  same site frames `/embed` and the parcel's own address, and the person sees
  what they may see in Parcel, a page that saves its data included. Comments stay in
  Parcel's own viewer. See deploy/README.md, "Parcels in another app".
- `parcel login` signs in at the server's sign-in provider: in the browser on
  this machine, with a short code (`--device`, where the provider offers it), or by
  pasting back the address a browser elsewhere ended on (`--no-browser`). It shows
  the account and asks before using it (`--yes` doesn't ask), and `--provider`
  chooses among several. The login is kept fresh by every command that uses it,
  and any number of them can run at once.
- The command line can sign in at the sign-in provider itself. Per provider,
  `AUTH_<ID>_CLI_CLIENT_ID` (a public client of its own there) and
  `AUTH_<ID>_CLI_AUDIENCE` turn it on, and the API then takes that client's access
  tokens beside `pcl_` tokens: `parcel:read` to read, `parcel:write` to change
  things. They can't make a `pcl_` token or approve another command line's login.
  Where a provider's tokens carry no email address, or its addresses aren't trusted
  (`AUTH_<ID>_TRUST_EMAIL`), somebody new to Parcel signs in on the web once first.
  `AUTH_<ID>_CLI_SCOPES` and `AUTH_<ID>_CLI_REVOKES_ONE` have defaults. Unset, as
  they are after upgrading, nothing changes for command lines released before this
  one, `parcel login` included; they keep working either way. The
  provider must know the server's address, `<app origin>/api` or
  `AUTH_<ID>_RESOURCE`, as an RFC 8707 `resource`, or ignore that parameter: the
  command line always sends it.
- `GET /api/v1/info` has `cli` on each provider with that set up, and the feature
  `cli-sign-in`.
- The server logs `old token used`, with the token's id and the caller's user
  agent, each time a `pcl_` token is accepted, on the API and at `/mcp`.
- The production and local service settings turn command-line sign-in on at
  slauth (`parcel-cli`, audience `parcel`).
- The post-deploy smoke signs in as `parcel-cli` too (`signin.cli`), and in
  production checks that this token is refused at `/mcp` and a connector's at the
  API.
- The local Keycloak realm has a `parcel-cli` client, and its image is 26.8.4
  (26.1.4 can't type access tokens `at+jwt`). Recreate the container:
  `docker compose rm -sf keycloak`.

### Changes
- A page of another site that opens Parcel in a window no longer keeps hold of it
  (`Cross-Origin-Opener-Policy: same-origin-allow-popups` on the web app). It could
  post messages to the parcel in the viewer, and one that does what any message says
  would have obeyed. Windows a parcel opens itself work as before, except that it
  loses its hold of one that shows Parcel.
  **A link to Parcel inside a sandboxed frame needs
  `allow-popups-to-escape-sandbox`** in that frame's `sandbox`: without it the
  browser now shows an error page in the new tab. Before, Parcel opened there, and
  worked if the sandbox had `allow-scripts allow-same-origin`. Parcel's own viewer
  and the frame that deploy/README.md describes have it.
  A page of Parcel that a browser had before the upgrade, open in a tab or kept, isn't
  protected until a navigation or a reload brings an answer with the header; an old
  one that something in between still holds doesn't count. Moving about inside the
  web app loads no page. Browsers enforce the header only over https or at a
  loopback address: an install at plain `http://` elsewhere doesn't get it.
- An address under `/assets/` with no file is answered with the web app's page, as
  any unknown address is, but no longer to be kept for a year. An asset that was
  missing for a moment, as during a deploy, could stay broken in a browser. Copies
  kept from before last until the browser drops them.
- The server, and `parcel-server migrate`, refuse to start with a
  `PARCEL_APP_ORIGIN` or `PARCEL_CONTENT_ORIGIN` that isn't an origin as it is
  written: `scheme://host[:port]`, with a host of letters, digits, `-` and `.`. Both
  go into security policies, where a `*` or a `;` means something else. Plain
  `http://` stays allowed. **Some values that worked are refused too**, because
  the server used to mend them. Write a port without a zero in front (`:443`, not
  `:0443`), an IPv4 address with its four parts (`127.0.0.1`, not `127.1`), a name
  that isn't ASCII in its `xn--` form, and nothing after the port but one `/` at
  most. A name with `_` in it, or an IPv6 address, was taken before but no browser
  showed a parcel with it.
- The command line refuses a server address with a user name or password in it, and
  its "run `parcel login`" advice names the server where a plain one would sign in
  somewhere else.
- With command-line sign-in on, the server also refuses to start with an
  `AUTH_<ID>_RESOURCE` at another address than `PARCEL_APP_ORIGIN`, or with
  `AUTH_<ID>_CLI_SCOPES` without `parcel:read`: no one could sign in with either.
- The web app's CLI setup and Tokens pages describe the new sign-in.
- The command line keeps its logins in `credentials/` in its config directory, one
  file per profile and server, and no longer uses the `token` in `config.toml`. A
  successful `parcel login` removes that token from the file but doesn't revoke
  it: do that on the web app's Tokens page.
- `parcel login --token` and `--with-token` are gone. `PARCEL_TOKEN` stays: it is
  sent as it is, before any login, and is never renewed.
- `parcel login` without a terminal never opens a browser and stops with exit 3,
  unless `--yes` comes with `--device` or `--no-browser`. There, `--device` ends
  the same way where the provider has no codes, and doesn't go on to pasting.
- `parcel logout` ends the login at the sign-in provider. When that can't be
  reached it says so and still forgets the login here. An API token that an older
  `parcel` saved is removed but, unlike before, not revoked.
- `parcel config show` has a `login` line, with the account and where it signed
  in, in the place of `token`.
- The command line follows a redirect only within the server's own address. With a
  server set to an `http://` address that redirects to `https://`, name the
  `https://` one.
- With several providers, a connector's allowed email domain goes by the address
  its own provider gave, no longer by whichever provider the person last signed in
  through.
- Sign-in: the OpenID Connect client is `stridelabs-login`, shared with the other
  apps, in place of Parcel's own. Existing sessions keep working.
- Sign-in: each provider after the first has its own callback address,
  `/auth/callback/<id>`, and an address finishes only sign-ins begun at its own
  provider. With one address for all, a provider that doesn't name itself in its
  answers could have another's code sent to itself (RFC 9700, 4.4).
- Sign-in is stricter about a provider: ID tokens are signed with RS256 only (nine
  kinds were taken before), have `iat`, have no `nbf` more than 60 seconds ahead,
  and name no other client in `azp`; a provider that announces `iss` in its
  answers must send it; one that lists its PKCE methods must list S256.
- A provider at a plain `http://` address must be at `localhost` or a loopback
  address, in development too.
- The server now refuses to start, naming the setting, with a client id that has a
  space or a character outside ASCII in it (such a client id could work before),
  with scopes without `openid`, or with an issuer that has a query, a fragment or
  a user name.
- Sign-in: a provider that goes away in the middle of one now gives "The sign-in
  provider is unavailable", not "Sign-in didn't complete".
- The post-deploy smoke is on kit version 6. Its deployment records, locks,
  incidents and summaries are in `~/.local/state/slsmoke/parcel/`, outside every
  checkout, so a worktree session can record a deploy. `/deploy_app` records a
  rollback the owner orders with `--incident <id> rolling-back`.

### Maintenance
- stridelabs-rust at the commit that has `stridelabs-login` (v0.14.2 and that
  crate; no release has it yet).

## v2026.12.25

Parcel can sign its sign-in at slauth, the first step to slauth requiring it
(slauth's plan 033). No migration. One new optional environment variable,
`AUTH_<ID>_CLIENT_KEY`; without it nothing changes. Production sets it: the
deploy needs version 1 of the secret `prod-parcel-slauth-client-key` (it exists).

### Added
- Sign-in: with `AUTH_<ID>_CLIENT_KEY` set (a PKCS#8 PEM, Ed25519 or P-256),
  the code exchange carries a signed client assertion (`private_key_jwt`). The
  boot log has the key's `kid`. An unusable key, a key beside a client secret,
  or the committed local key in production stops the boot. The local stack
  signs with `dev/slauth/parcel-client-key.pem`. Setup:
  `deploy/README.md`, "The slauth client key".
- `GET /version`: the release tag and commit the server was built from.

### Changes
- Sign-in: when the provider refuses Parcel itself (`invalid_client`), the log
  line says which variable to check.
- Production logs in Cloud Logging's format (`LOG_FORMAT=cloud`), so its lines
  have a `severity` and a `severity>=ERROR` filter finds them. A query on
  `jsonPayload.level` or `jsonPayload.fields.*` needs `severity` and
  `jsonPayload.*` instead.
- Logs: the per-request line has the method and the redacted path itself, in
  every format. Its target is now `parcel_server::http::server`.

### Maintenance
- stridelabs-rust v0.14.0.
- The slauth client key is deployed as a numbered secret version
  (`SLAUTH_CLIENT_KEY_VERSION` in `deploy/env.*`), so a new version reaches the
  service only by a reviewed change and a deploy.
- Deploys accept only a release tag (`vYYYY.MM.DD` or `vYYYY.MM.DD.N`);
  `deploy.sh` refuses anything else before it calls Google Cloud.
- The post-deploy smoke is on kit version 4: it matches a release tag that is an
  image index to what Cloud Run serves, and treats a deploy history it can't
  attribute as unsafe to roll back alone. Server images are now pushed without
  provenance, and deploy runs are titled with their environment and tag.
- The post-deploy smoke is on kit version 5. `/deploy_app` passes the record id
  that `--record` prints (`--record-id`) to `--deployed`, `--superseded`,
  `--abandon` and the smoke, so a late command never closes a later deploy's
  record.
- `/deploy_app` names the revision its run made, so a second deploy taking over
  ends the smoke without an incident, and it doesn't roll back a failure caused
  by the database's plan limit. The image build ignores `smoke-users.toml` at any
  depth.

## v0.2.3

Portable cross-agent skill installation and the first Arch Linux / Omarchy
packages for `parcel`.

### Added
- **Portable `parcel skill install`** (#44) — installs and refreshes a single
  managed copy under `~/.agents/skills/parcel/` (`.parcel-managed` marker) with
  a per-skill relative symlink into `~/.claude/skills/parcel`, supporting
  `--no-claude`, `--project`, `--claude`, `--force`, and `--json`, plus
  four-phase preflight, pinned directory swaps, rollback, and Claude plugin
  overlap advisory. Project installs now default to `./.agents` only; add
  `--claude` for the project link. Back up and move aside old unmarked copies
  before migrating. See the
  [installer reference](skills/parcel/references/cli.md#skill-install).
- **Arch Linux / Omarchy packages** (#37) — `release-cli.yml` now builds and
  publishes `parcel-<version>-1-{x86_64,aarch64}.pkg.tar.zst` alongside the
  `.deb`s and Homebrew tarballs to the `stridelabs` pacman repository
  (`pkgs.stridelabs.ai`).

### Maintenance
- Refreshed Rust CLI dependencies and security advisories (`serde_json`,
  `stridelabs-rust`, `rmcp`, `pulldown-cmark`, and workspace lockfile).

## v2026.12.19

The web sign-in names Parcel's API to slauth the RFC 8707 way, and checks
RFC 9207 `iss` on every callback (slauth's plan 032, step 7 for parcel's
web sign-in). No migration. One new environment variable,
`AUTH_<ID>_RESOURCE`, which production sets for slauth.

**Rollback floor:** with `AUTH_SLAUTH_RESOURCE` set, slauth can't roll
back below v2026.12.15.2: an older slauth answers every `resource` with a
400.

### Changes
- Sign-in: `AUTH_<ID>_RESOURCE` (off unless set) sends RFC 8707 `resource`
  on the authorization request. Parcel never sends `audience`. Production
  sets `AUTH_SLAUTH_RESOURCE=https://${APP_DOMAIN}/api` (that is,
  `https://parcel.stridelabs.ai/api`) and the local stack (prox.yaml)
  `https://parcel.local.stridelabs.ai/api`. These are exactly slauth's values,
  because slauth answers an unknown resource with a raw JSON 400. slauth's
  token `aud` stays `["parcel"]` (#43).
- Sign-in: the callback's `iss`, when present, must be the issuer the
  sign-in went to. This now applies to error answers too, not only before
  a code is redeemed. A mismatch has its own message (`error=issuer`) (#43).

## v2026.12.15

slauth's RFC 9068 access tokens (its plan 032, step 4 for parcel). No
migration, and no environment variable changes.

**Rollback floor:** this release accepts only access tokens typed `at+jwt`
on `/mcp`, so slauth can't roll back below v2026.12.15 while it runs.

### Changes
- MCP: only access tokens typed `at+jwt` (RFC 9068) are bearer tokens. An
  ID token, or an access token from a slauth older than v2026.12.15, is a
  `401 invalid_token`. `pcl_` tokens are unchanged (#42).
- The key fetches (MCP and the web sign-in's ID-token check) name the app:
  `User-Agent: stridelabs-auth/0.13.0 (parcel)` (#42).

### Updates
- stridelabs-rust v0.13.0 (from v0.11.3), every stridelabs-* crate (#42).

## v2026.12.14

One fix since v2026.12.12. No migration, and no environment variable
changes.

### Fixes
- MCP: a first connection from someone Parcel has never seen, with no
  `email` in the access token, is now told to sign in to Parcel on the web
  once (a tool error), instead of "this sign-in carries no usable email".
  slauth's connector tokens stop carrying `email` in its plan 032; known
  users are unaffected with or without it (#41).

## v2026.12.12

Dependency and security updates since v2026.10.27.2. No migration, and no
environment variable changes.

### Security
- rmcp 3.9 and later fix RUSTSEC-2026-0461 (an unbounded tool cache that
  made-up tool names could grow), -0457 and -0462; the server now runs
  3.13. pulldown-cmark 0.13.6 (RUSTSEC-2026-0433), the serde_json
  advisory fixes, and libsqlite3-sys 0.40 (RUSTSEC-2026-0459, in the lock
  only) are also in.

### Updates
- stridelabs-rust v0.11.3 and sqlx 0.9.1. Operator note: from sqlx 0.9.1, a
  `PGHOSTADDR` in the environment redirects the database connection even
  when `DATABASE_URL` names a host. The Cloud Run manifest sets none.
- rmcp 3.13 logs MCP payloads at TRACE (DEBUG before). Parcel caps rmcp at
  ERROR, so production logs are unchanged.
- hmac 0.13 and sha2 0.11. Signatures and hashes are unchanged, so existing
  sessions and content links keep working.
- Frontend: Vite 8, React 19.3, lucide-react 1.x and Biome 2.6, plus the
  rest of the dependencies at their newest versions. No visible change.
- Image: bun 1.4.5 for the SPA build, on the current distroless base.

### Tooling
- CI: setup-rust-toolchain v2, cargo-deny 0.22.3, current action pins.
- Test harness: with `DATABASE_URL` unset, the suite refuses a non-loopback
  `PGHOSTADDR` before it creates or drops anything.
- `.env` is tracked through envsecrets (`# envsecrets` in `.gitignore`).

## v0.2.2

A CLI fix for `parcel restore` against production. Nothing changes in the
plugins.

### Fixed
- `parcel restore` works against production: its body-less `POST` now
  states `Content-Length: 0`. Google's front end in front of Cloud Run
  answered it with 411 Length Required, in every CLI release so far.

## v2026.10.27.2

stridelabs-rust v0.11.1. No migration and no environment variable changes.

### Fixed
- A publish containing a 0-byte file no longer fails with a 500 on GCS:
  the upload now states `Content-Length: 0`, which Google's front end
  requires on an HTTP/1.1 `POST` (it answered 411). stridelabs-rust is at
  v0.11.1, which carries the fix.

## v0.2.1

The CLI and both plugins for the server's relaxed search (server
`v2026.10.27`). Against an older server everything works as in v0.2.0.

### CLI (`parcel`)
- `parcel list -q` prints "No exact matches; showing parcels that match any
  of the words." on stderr above a relaxed list; `--json` output is the
  body, which carries `"relaxed": true`.

### Claude Code plugins
- `parcel` and `parcel-mcp`: the skills describe the search rule (every word
  must match; when nothing does, parcels matching any of the words come back,
  best first, marked relaxed; quotes, `-word` and `or` turn that off) and
  what to do with a relaxed list.

## v2026.10.27

Search and database hardening, the shared GCS client, stridelabs-rust
v0.11.0 and MCP log caps (plans 002 and 003). Migration 0009 is additive and
no environment variable changes; an older CLI keeps working, and the server
deploys before the CLI.

### Changed
- **Deadlocks are retried once.** A publish, new version, restore, PATCH,
  tag rename or tag delete that hits a deadlock or serialization failure
  (SQLSTATE 40P01/40001) is retried once after a short jittered wait,
  instead of failing with a 500. Blob uploads are not repeated.
- **Database errors are logged value-free.** Unexpected database errors are
  logged with the call site, SQLSTATE and a fixed description only, never
  PostgreSQL's message, DETAIL or HINT (which can quote input values).
- Search vectors are rebuilt only when a parcel's title, description, tags
  or page text actually change (migration 0009), so a visibility-only change
  or a new version over already-empty page text no longer recomputes them.
- A search `q` (or `/tags` `prefix`) containing a NUL character is a 400; it
  was a 500.
- **Search falls back to any word.** `q` (`GET /api/v1/parcels`, the web
  app's search, `parcel list -q`, MCP `list_parcels`): every word must
  match; when nothing does, parcels matching any of the words are returned,
  best first, and marked relaxed; operators (quotes, `-word`, `or`) turn that
  off, and so does a query of one word or one token (`plan-002`, `e-mail`).
  Relaxed results rank by how many of the words they have, then relevance,
  and their snippets mark every matched word. `ParcelList` and `TagList`
  gain `relaxed: true` (absent when false); `GET /api/v1/tags` takes
  `mode=auto|exact|relaxed` (default `auto`: as the list decides), and the
  web app's facet counts follow the list's mode. The MCP `list_parcels`
  (every `which`) and `list_tags` pages carry `relaxed: true` too. New
  feature `search-relaxed` in `/api/v1/info`.
- `parcel list -q` prints "No exact matches; showing parcels that match any
  of the words." on stderr above a relaxed list (`--json` output is the
  body, unchanged but for the flag); the dashboard shows the same notice.
  Older CLIs (and their skills) show relaxed results without the notice:
  they ignore the new field.
- After uploading a new version in the web app, the viewer lands on the
  parcel's canonical address (`/@handle/slug` when it has a slug), as a new
  parcel does, also when the upload started from a pinned old version.
- **Storage:** the GCS blob store now runs on the shared `stridelabs-gcp`
  client (parcel's own GCS client and token code are gone). Env vars and object
  names are unchanged, and production's metadata-server token request is the
  same request. Behaviour notes: a `GOOGLE_CREDENTIALS` key without a `type`
  is taken as `service_account`; a key that is set is validated at startup
  (it must sign, and its `token_uri` must be https or loopback http), as is
  `GCS_BUCKET`'s name, and the server refuses to start rather than fail the
  first request; transient GCS failures (408, 429, 500, 502, 503, 504,
  dropped connections, token-endpoint hiccups) are retried — writes and
  deletes up to 3 attempts of 60 s each, retrying within 30 s; reads up to 2
  attempts of 30 s each, retrying within 10 s; an attempt that timed out is
  never retried; a read stops at `max(entry/file limit,
  PARCEL_MAX_UPLOAD_BYTES, 64 MiB)` bytes; GCS errors are the library's
  value-free ones, and the existence check's operation label is now `exists`
  (was `stat`).
- MCP tool arguments and results (page HTML, file contents, comment text,
  page data, queries) never reach the server log, at any `RUST_LOG`; parcel
  logs only identifiers and outcomes. rmcp logs only errors. The server
  refuses to start if logging can't be installed.
- The stridelabs-rust crates are at v0.11.0, which includes the
  empty-key-set fix: an empty JWKS is a failed fetch, so MCP answers 503
  rather than 401.

## v0.2.0

The CLI and both plugins for the server's tags, slugs, search and pages
(server `v2026.10.25`, which has the full list). Against an older server the
CLI refuses the new flags with "this server doesn't support … yet" instead of
silently ignoring them; everything from v0.1.2 keeps working.

### CLI (`parcel`)
- **Refs everywhere:** any `<ref>` takes an id, a `/p/<id>[/v/<n>]` or
  `/@handle/slug?v=&page=#fragment` URL, `@handle/slug`, or one of your own
  slugs.
- **Organize:** `publish --tag/--kind/--slug/--project` (inside a git repo a
  new parcel gets `project:<origin repo>` automatically; `--no-auto-tags`,
  `--no-source`), `--slug` upserts so republishing from any machine versions
  the same parcel; `update --add-tag/--remove-tag/--set-tags/--slug/
  --archive/--unarchive`; new `tag`, `archive`, `unarchive`, `tags`
  (`rename`, `delete`) and `handle`.
- **Find:** `list --tag/--project/--kind`, `-q` full text with a snippet
  under each match, `--all`, `--archived`/`--archived-only`.
- **Link and pages:** `link <ref> [--page PATH] [--markdown]` and
  `open --page` print the clean (canonical) URL; `info` shows tags, slug,
  archive state, pages with titles and the version's source (owner only).
- Each publish records a credential-free source (repo, branch, commit,
  host, CLI version); the server shows it only to the owner.

### Claude Code plugins
- `parcel`: the skill teaches organizing and finding parcels (tag
  conventions and kinds, slugs for plans, look before publishing, how
  search matches).
- `parcel-mcp`: the skill covers the 25 MCP tools, including `list_tags`,
  `rename_tag`, `delete_tag`, slug upserts and refs.

## v2026.10.25

Tags, slugs, archive, full-text search and pages (PLAN.md, "Tags, slugs,
archive and search (v0.5)"). Everything is additive: an older CLI keeps
working against the new server, and the server deploys before the CLI.

### Added
- **Tags and archive.** Up to 20 free-form tags per parcel (the conventions
  `project:<repo>` and `kind:<plan|discovery|research|report|review|dashboard|
  prototype|notes>`; others are topics), `GET /api/v1/tags` (counts over the
  parcels a filter selects), `POST /api/v1/tags/rename` (merges) and
  `/tags/delete`, and `archived` on `PATCH` (archived parcels stay viewable by
  URL; a new version un-archives). Migration 0006.
- **Unified, searchable listing.** `GET /api/v1/parcels` takes `scope`
  (`mine`, `shared`, `all`), repeated `tag` (all of them), `archived` and `q`:
  full text over title, description, tags and the entry page's text
  (stemmed, every word must appear; quotes, `or`, `-word`), with ids, titles,
  descriptions and slugs also matched by substring. Results are ranked and
  carry a `match` snippet as text segments. Page text is extracted after a
  publish commits and swept up by a backfill loop every minute;
  **`parcel-server reindex`** drains the backlog at once (run it after the
  deploy that adds search). `/api/v1/shared` is unchanged.
- **Handles, slugs and clean URLs.** `/@<handle>/<slug>` next to `/p/<id>`
  (which works forever). Each user has a handle (`PATCH /api/v1/me`; old
  handles stay reserved and keep resolving), a parcel an optional slug
  (`<repo>/<plan-name>`, up to four segments), and a renamed slug redirects.
  `GET /api/v1/parcels/by-slug`; a miss and a private parcel are the same 404.
  `ParcelSummary` gains `tags`, `archived_at`, `slug`, `owner_handle` and
  `canonical_url`; `url` stays `<app>/p/<id>`. Migration 0007.
- **Publish upsert.** `slug` on a publish creates the parcel the first time
  and adds a version to it after that, from any machine, following the
  owner's redirects; two first publishes of one slug make one parcel.
  `PublishResult.created`; `base_version` is honoured.
- **Version source.** Each version records where it came from (repository
  without credentials, branch, commit, machine, client), visible to the owner
  only, never holding a credential.
- **Pages within a parcel.** A version's `.html`/`.md` files are listed with
  their titles (`pages`, `FileEntry.page_title`, migration 0008); the viewer
  has a Pages menu and `?page=` deep links, `view?path=` mints a grant for one
  page, and a non-entry Markdown file renders as a styled page when opened as
  one (`fetch()` still gets the raw text; `Vary: Sec-Fetch-Dest, Accept`). The
  page helper reports the URL fragment.
- **`ServerInfo.features`** (`tags`, `search`, `archive`, `slugs`, `pages`),
  so a newer client refuses a parameter an older server would ignore.
- **CLI.** `parcel publish --tag/--kind/--project/--slug/--no-auto-tags/
  --no-source` (inside a git repository a new parcel gets `project:<repo>`),
  `parcel list --tag/--project/--kind/-q/--shared/--all/--archived/
  --archived-only` (snippets under matching rows), `parcel update
  --add-tag/--remove-tag/--set-tags/--slug/--archive/--unarchive`, and the
  new `tags` (`rename`, `delete`), `tag`, `archive`, `unarchive`, `link`
  (`--page`, `--markdown`), `handle` commands; `open --page`. Every REF takes
  an id, a `/p/<id>` or `/@handle/slug` URL, `@handle/slug` or one of your
  slugs. `PARCEL_PROJECT` names the project.
- **MCP** (25 tools, was 22): `list_tags`, `rename_tag`, `delete_tag`;
  `list_parcels` takes `which`, `query`, `tags` and `archived`;
  `publish_parcel` takes `tags` and `slug` (upsert); `update_parcel` takes the
  organization fields; `get_parcel` returns `pages`; every `parcel` argument
  takes the ref forms. Output stays a superset of what existing clients read.
- **Web app.** Dashboard with a Mine/Shared/All toggle, facet sidebar
  (projects, kinds, tags with filter-scoped counts), token search with
  autocomplete, filter chips, snippets, a show-archived toggle and shareable
  URL state; tags and slug in Edit details and Upload; a Tags page to rename,
  merge and delete; a handle dialog; viewer badges, canonical link, Source
  block for the owner.
- **Skills.** The CLI skill and the `parcel-mcp` skill teach "organize and
  find": look before publishing, tag `project:`/`kind:`, slug plans
  `<repo>/<plan-name>`, `parcel link`, archive, pages and how search matches.

### Changed
- **stridelabs-rust v0.6.0 → v0.10.0** (all crates; adds stridelabs-postgres).
  `/mcp` answers 503 (not 401) for a token whose `kid` the key cache hasn't
  seen yet; JWKS sets are never served past their TTL. Advisory fixes in the
  lock: tokio 1.54.1 (RUSTSEC-2026-0386), rustls-webpki, webpki roots,
  ctutils, and `zip` 9 via utoipa-swagger-ui 10.0.2 (RUSTSEC-2026-0367/8/9).
- **Operator-facing:** `DATABASE_URL` is checked before sqlx parses it, so a
  bad URL's error no longer quotes it; a **`channel_binding` parameter is
  refused** at startup (sqlx can't do channel binding; store the URL without
  it, as deploy/README.md says), and `migrate` and `serve` with
  `RUN_MIGRATIONS` **refuse a Neon pooled URL** (use the direct one for
  migrations) with a message that doesn't contain the URL. Check the
  `DATABASE_URL` secrets before deploying.
- Logging silences sqlx's pool and URL-option targets, which can print raw
  errors and URL parameter values; migration and readiness errors are
  rendered without row or URL text.
- Mixed-revision rollover: a publish by the previous revision still
  invalidates search text and un-archives (database triggers); in the window
  where both revisions run, a transaction can fail with a deadlock (40P01)
  and the client retries.
- Dev builds use line-tables-only debug info (none for dependencies).

### Fixed
- Refs: `?v=` pins only clean (`/@handle/slug`) and slug refs; an id URL is
  pinned by `/v/<n>`, as the web app reads it.
- The web app refreshes cached slug resolutions after a delete, publish, slug
  or handle change, so a reused name never opens the parcel that held it.
- The functional suite rebuilds the released-CLI worktree when CI's cache
  restored its folder without the worktree.

### Security
- `make lint` and CI now run `cargo deny --locked check` (advisories, yanked
  and unsound crates over the whole graph) and `scripts/crypto-guard.sh`
  (neither `ring` nor `rsa` anywhere in the graph).
- The test harness refuses a `DATABASE_URL` that isn't local before it drops
  or creates schemas, and test pools keep their own `search_path` when
  `DATABASE_URL` is set (`make test` runs that check a second time).
- Snippets and page text are rendered as text everywhere (React text nodes,
  the CLI's `printable()`); Biome's `noDangerouslySetInnerHtml` is an error.

## v0.1.2

The first release of the `parcel` CLI and the two Claude Code plugins
(`brew install charliek/tap/parcel`, or `sudo apt install parcel` from
apt-charliek; `/plugin marketplace add charliek/parcel`). Server releases keep
their own date tags; see RELEASING.md, "Two release streams". (v0.1.1 was
tagged but never published: its version bump missed `openapi.json`, so CI
failed and the release workflow refused it; `update-version.sh` bumps it now.)

### CLI (`parcel`)
- Sign in with a browser device flow (`login`, `logout`, `whoami`), then
  `publish` a file or folder as a new parcel or a new version of one (merge or
  replace, `--base-version` conflict checks); `list` (yours or `--shared`),
  `info`, `cat`, `pull`, `versions`, `restore`, `update`, `delete`, `open`.
- Sharing by email (`share`, `unshare`, `shares`), comments left in the viewer
  (`comments list|add|reply|resolve|reopen|delete`) and page data (`data
  list|get|set|update|delete|clear`). `--json` prints the API's response.
- `skill install` writes the bundled agent skill for Claude Code, craze and
  opencode. macOS and Linux, amd64 and arm64; rustls on aws-lc-rs with the
  OS trust store plus Mozilla roots.

### Claude Code plugins
- `parcel-mcp`: Parcel's MCP server (`https://parcel.stridelabs.ai/mcp`,
  OAuth client `parcel-claude-code`, callback port 3118) and a skill for the
  publish → comment → revise loop. No CLI needed.
- `parcel`: the CLI skill; needs the CLI.

## v2026.10.18

### Changed
- Migration 0005 drops `users.sub`, the pre-provider identity column that
  0003 copied into `user_identities` and kept only for the v0.3 rollover. It
  refuses to run if a user with a legacy `sub` has no identity.

## v2026.10.17.3

### Added
- MCP tools for the feedback loop and page data, so MCP is as complete an
  agent interface as the CLI: `list_comments`, `add_comment`,
  `reply_comment`, `resolve_comments` (with a reply), `reopen_comment`,
  `delete_comment`; `list_data`, `get_data`, `set_data`, `update_data`,
  `delete_data`; and `restore_version`. Comments written through MCP are
  recorded and shown "via MCP" (migration 0004); comment bodies are labeled
  as other people's words wherever an agent reads them.
- Claude Code plugins in this repo's marketplace: `parcel-mcp` (the MCP
  server with its OAuth client and callback port, plus a skill for the
  publish → comment → revise loop) and `parcel` (the CLI skill). Both release
  with the CLI (`update-version.sh`, `release-cli.yml`).

## v2026.10.17.2

### Added (v0.4: MCP server)
- An MCP server at `<app>/mcp` (`PARCEL_MCP_ENABLED`, `PARCEL_MCP_PROVIDER`,
  `PARCEL_MCP_JWKS_URL`) on the new shared crate stridelabs-mcp
  (stridelabs-rust v0.6.0, which all stridelabs-* pins move to): stateless
  Streamable HTTP, RFC 9728 metadata, slauth access tokens minted for the
  resource (or `pcl_` tokens). Tools: `whoami`, `list_parcels`, `get_parcel`,
  `read_file`, `publish_parcel`, `update_parcel`, `delete_parcel`,
  `list_shares`, `share_parcel`, `unshare_parcel` — the REST API's operations
  and rules, one audit line per call. Connect claude.ai with client ID
  `parcel-claude`, Claude Code with `parcel-claude-code` (README).

### Changed (maintenance)
stridelabs-rust v0.5.0 and the dependency majors that come with it (their
types are in those crates' signatures); no API change beyond what is listed.
- stridelabs-* v0.4.0 → v0.5.0, reqwest 0.12 → 0.13, sqlx 0.8 → 0.9,
  jsonwebtoken 9 → 11, tower-http 0.6 → 0.7, utoipa 5 → 6 (utoipa-axum 0.3,
  utoipa-swagger-ui 10), rand 0.9 → 0.10.
- One crypto provider, aws-lc-rs, instead of ring: rustls (outbound HTTPS,
  Postgres TLS) and jsonwebtoken (ID tokens, GCS service-account assertions).
  ring is compiled nowhere, and the lock no longer has `rsa`
  (RUSTSEC-2023-0071) or the yanked `zip 3.0.0`.
- The server's outbound HTTPS trusts the OS store (the image's CA bundle)
  through rustls's platform verifier, no longer bundled roots as well.
  Postgres TLS still verifies against bundled roots (`sslmode=verify-full`).
  The CLI trusts the OS store plus bundled Mozilla roots, as before.
- The built SPA answers with strong `ETag`s, so reloading the app shell
  (`Cache-Control: no-cache`) revalidates to a 304. A file path with a
  trailing slash now gets the app shell instead of the file.
- `openapi.json` (utoipa 6): responses without a description now carry
  their status's reason phrase (OpenAPI 3.1 requires one; utoipa 6 drops an
  empty one), and an optional `$ref` lists the `$ref` before `null`. Paths,
  schemas and types are unchanged.
- Logs: the request span's id field is `requestId` (was `request_id`), the
  key Cloud Logging lines correlate on.

### Added
- `LOG_FORMAT=cloud`: Google Cloud Logging lines (`severity`, a top-level
  `message`, `requestId`). Opt-in: production stays `json`, because Cloud
  lines carry no span fields, so the per-request line would lose its method
  and path.

## v2026.10.17

- The sign-in button reads "Stride Labs" in production (`AUTH_SLAUTH_LABEL`).
- Dependency advisories patched (lock only): h2 0.4.20 (RUSTSEC-2026-0258),
  rustls 0.23.46, quinn-proto 0.11.19; chacha20 off a yanked release.

## v2026.10.16

First production release: `parcel.stridelabs.ai` (app) and
`parcelcontent.stridelabs.ai` (content) on Cloud Run + Neon + GCS. The repo
is public on GitHub; CI runs the Rust, functional, frontend and Playwright
suites and builds the production image. Releases go through `/deploy:build`
(date tag → `release.yml` builds the image) and `/deploy_app` (`deploy.yml`:
migrate job, then the service), authenticated by Workload Identity Federation.

### Added (v0.3: sign-in providers and sharing)
- Server-side OIDC sign-in through one or more providers at once (slauth, Okta,
  Keycloak, …): `AUTH_PROVIDERS` + `AUTH_<ID>_*`, per-provider allowed email
  domains, verified emails required (or `TRUST_EMAIL`), optional provider
  logout. The browser holds a signed session cookie; no provider tokens are
  stored. A person signing in through two providers with one email is one user.
- Sharing: `private` parcels can be shared with people by email as viewer or
  commenter (even before they first sign in); new `internal` visibility for
  everyone signed in; `PARCEL_ALLOW_PUBLIC=false` turns public links off.
  Unsharing or narrowing visibility stops open pages at once. "Shared with me"
  (`GET /api/v1/shared`). `parcel share`/`unshare`/`shares`, `parcel list
  --shared`, `--internal`.
- Sign out everywhere; `users.disabled_at` blocks a person at once;
  `PARCEL_TOKEN_LOGIN_MAX_AGE_DAYS` pauses API tokens of people who haven't
  signed in on the web lately (so offboarding at the provider reaches them);
  `PARCEL_SESSION_TTL_SECS`.
- A local Keycloak (`docker compose --profile keycloak`) for trying several
  providers.

### Changed (v0.3)
- `AUTH_MODE=slauth` is now `oidc` (the old value still works);
  `SLAUTH_JWKS_URL` and `SLAUTH_AUDIENCE` are no longer read. The API no
  longer accepts slauth access tokens as bearers: the web app uses its
  session cookie, the CLI and agents `pcl_` tokens.
- `/api/v1/info`'s `auth` is now `{mode, providers}`, plus `allow_public`.

### Added (v0.2: comments, live updates, page data)
- Live updates: the viewer polls `/api/v1/parcels/{id}/activity` and reloads
  the page when a new version is published.
- Comments: threads numbered per parcel, optionally pinned to a spot on the
  page from the viewer's comment mode; replies, resolve/reopen, edit, delete.
  The owner, and signed-in users on public parcels, can comment. `parcel
  comments` (list/add/reply/resolve/reopen/delete) for agents.
- Page data: per-parcel JSON collections (`/api/v1/parcels/{id}/data`, and
  `/d/{token}` on the content origin for the page itself). Viewers read; only
  the owner writes. `parcel data` (list/get/set/update/delete/clear).
- The page helper script, added to every HTML page on the content origin:
  in-memory `localStorage`/`sessionStorage`/`document.cookie` so sandboxed
  pages don't throw, the `window.parcel` API, and the comment-mode bridge.
- `PARCEL_MAX_DATA_BYTES` (10 MiB per parcel) and `PARCEL_MAX_DATA_VALUE_BYTES`
  (256 KiB per value).

### Added
- `parcel-server`: slauth-authenticated API for publishing HTML parcels with
  supporting files, versions (merge/replace, optimistic concurrency, restore),
  visibility, configurable size/count/quota limits, a CSP-sandboxed content
  origin behind HMAC capability URLs, Markdown entry pages, content-addressed
  blob storage (filesystem, GCS) with grace-period GC, `pcl_` API tokens and a
  device-flow CLI login. OpenAPI document committed and pinned; Swagger UI in
  development.
- `parcel` CLI: login/logout/whoami, publish (file or folder), list, info, cat,
  pull, update, versions, restore, delete, open, `skill install`.
- The `parcel` agent skill for Claude Code, craze and opencode.
- React web app: dashboard, sandboxed viewer, uploads, tokens, CLI approval.
- Functional (pytest) and Playwright suites; Docker image; Cloud Run deploy
  templates and workflows (prepared, not yet run).
