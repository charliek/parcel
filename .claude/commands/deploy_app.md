# Deploy Command

Deploy parcel to production Cloud Run via the `deploy.yml` GitHub Actions
workflow (migrate job, then the service; the same steps as
`deploy/deploy.sh`).

Production is the only deploy target for now: there is no staging
environment (`deploy/env.staging` is prepared, but nothing exists in GCP).

## Arguments

- Optional first argument: image tag to deploy (e.g., `v2026.10.16`). If
  omitted, the command prompts.

## Steps

1. **Determine image tag**: If no image tag argument was provided:
   - Look up the 3 most recent `v*` git tags: `git tag -l "v*" --sort=-v:refname | head -3`
   - Present them via AskUserQuestion with the most recent as the first option
     marked "(Recommended)"
   - The user can also type a custom tag via the "Other" option

2. **Verify image exists**: Confirm the tag exists in Artifact Registry
   - Run: `gcloud artifacts docker images list us-central1-docker.pkg.dev/projects-413401/stridelabs/parcel --include-tags --filter="tags=<TAG>" --format=json`
   - `release.yml` builds it when `/deploy:build` pushes a date tag. If the tag
     doesn't exist (or that workflow is still running:
     `gh run list --workflow=release.yml -L 3`), inform the user and suggest
     running `/deploy:build` first. Stop.

3. **Local smoke, before anything is dispatched.** The owner's local stack
   (`docker compose up -d`, `prox up -d`, slauth up) must be running this
   release's commit. In the main checkout run `scripts/smoke.py local --tag <TAG>`.
   - Exit 0 is required. Exit 1 stops the deploy.
   - `signin.cli` signs in as `parcel-cli`, so the local slauth must have that
     client; parcel's settings for it are in `prox.yaml`.
   - Exit 3, no local stack, or a stack on a different commit: say so and let
     the owner decide.
   - Never start or restart a stack in another repo's checkout (slauth's).
   - prox (v0.2.4+) records headers and bodies verbatim while capture is on, so
     the smoke user's password and cookies would land in its capture. Capture
     is per prox project: the kit posts the password to slauth's local login
     and parcel's cookies through parcel's project. Capture must be off for
     BOTH the parcel and the slauth projects (`prox up -d --no-capture` in
     each, or `proxy.capture.enabled: false`). Slauth's stack is the owner's
     to restart: if either has capture on, say so and let the owner decide.
     Never restart slauth's stack.

4. **Deployment record.** Run `scripts/smoke.py production --record --tag <TAG>`.
   On the **first production run of this smoke**, run
   `scripts/smoke.py production --record --report-only --tag <TAG>`.
   - **Keep the record id**: the first word after `RECORD` on the first
     `RECORD` line it prints (`deploy-production-<TAG>-<UTC time>`). It is
     `<id>` in every step below, typed out in full (a shell variable doesn't
     survive between commands), so a late command never closes a later
     deploy's record.
   - Show its printed lines to the user in the confirmation, before
     dispatching: the serving tag and revision, the rollback command with the
     target filled in, safe alone yes/no with the reasons, `git log` of what a
     rollback would undo, and `report_only`.
   - parcel's rollback is not safe alone until it is rehearsed in production,
     and then only back to a release built with `provenance: false`
     (`deploy/README.md`, "Rollback"; the kit also reads deploy history by
     `deploy.yml`'s `run-name`). Until it says yes, a production FAIL means
     alert, don't act. Say so rather than hiding it. Nor is a failure that is
     the database's plan limit a reason to roll back ("Database limit" below).
   - A record whose deploy never serves is released with
     `scripts/smoke.py production --abandon --record-id <id>`.
   - The records, locks, incidents and summaries are in
     `~/.local/state/slsmoke/parcel/`, outside every checkout, so this works from
     a worktree too; a session sandboxed to its worktree needs write access to
     that directory. Until every session of parcel has kit 6, don't run two of
     its deploys or smokes at once, and don't go back to kit 5.

5. **Dispatch, then watch that exact run.** Before dispatching, list the
   `deploy.yml` dispatch run ids:
   `gh run list --workflow=deploy.yml --event workflow_dispatch -L 20 --json databaseId,createdAt,status`
   - `gh workflow run deploy.yml --ref main -f environment=production -f image_tag=<TAG>`
   - Poll the same list until a new id appears. Exactly one new id is the
     run. Zero after a minute, or more than one: stop and ask the owner
     (another dispatch raced). Never "the newest run".
   - `gh run watch <run id> --exit-status`
   - After it ends, get the attempt for `--attempt`:
     `gh api repos/charliek/parcel/actions/runs/<run id> --jq .run_attempt`
     (gh 2.45 here lacks the `attempt` field in `gh run list`).

6. **However it ends, name the revision the run made, then read the actual
   traffic.** `gcloud run services replace` prints no revision name, so read
   it back:
   - the run's window: `gh run view <run id> --json createdAt,updatedAt`
   - the tag's digest: `gcloud artifacts docker images describe us-central1-docker.pkg.dev/projects-413401/stridelabs/parcel:<TAG> --format='value(image_summary.digest)'`
   - the revisions: `gcloud run revisions list --service parcel --region us-central1 --project projects-413401 --limit 10 --format='table(metadata.name,metadata.creationTimestamp,spec.containers[0].image)'`
   - the other runs: the `gh run list` of step 5 again, with `updatedAt` added
     to `--json` and `-L 1000`. That must be the whole history (a rerun of an
     old run sits far down the list): if it returns 1000 runs, it may not be,
     so stop as for an overlapping run.

   `<REVISION>` is the one revision created inside the window whose image ends
   in `@<digest>`. The window and the image don't prove whose it is, so
   **stop if another `deploy.yml` run was queued or running at any time inside
   the window, or more than one revision matches**: run no `scripts/smoke.py`
   step, report both runs with the traffic lines, and the owner decides (the
   record and its lock stay). A `deploy.sh` run by hand in the same window
   shows in no run list; say so if you know of one. Never take `<REVISION>`
   from what serves now.

   Then the traffic:
   `gcloud run services describe parcel --region us-central1 --project projects-413401 --format='yaml(metadata.generation,status.observedGeneration,status.conditions,status.traffic,status.latestReadyRevisionName)'`

   A cancelled or failed run can leave Cloud Run still working on its change,
   which may take traffic later. So run `--abandon` below only once the service
   has settled: `status.observedGeneration` equals `metadata.generation` and
   the `Ready` condition is `True` or `False`, not `Unknown`. Until then read
   again; if it doesn't settle, keep the record and report the pending state.
   `<REVISION>` **served** if the run succeeded, or its log shows that
   `gcloud run services replace` finished before a later step failed. If the
   log can't settle that, treat it as served.

   - **No revision matches** (the run made none that can be told): never run
     `--deployed`, since what serves may be a later deploy's. If the record's
     serving revision (the one `--record` printed) still serves 100%, run
     `scripts/smoke.py production --abandon --record-id <id>` and report that the deploy put
     nothing new in service. Otherwise stop: report the traffic lines and the
     owner decides. Stop either way.
   - `<REVISION>` serves 100%: run
     `scripts/smoke.py production --deployed --record-id <id> --tag <TAG> --expect-revision <REVISION> --workflow-run <run id> --attempt <n>`,
     then step 7. A workflow failure after traffic moved is reported
     separately, and the smoke still runs.
   - `<REVISION>` served, but what serves now is the record's serving revision
     (the one `--record` printed): someone moved traffic back. Run neither
     `--superseded` nor `--abandon` (the kit refuses the first here); report it
     and the owner decides. Stop.
   - `<REVISION>` served, but a newer revision serves now, or `--deployed` is refused for that reason: another deploy replaced
     it. Run `scripts/smoke.py production --superseded --record-id <id> --tag <TAG> --expect-revision <REVISION>`,
     which closes the record, never smoked, and releases the deploy lock.
     Report it, and tell the user what serves. Stop.
   - `<REVISION>` never served, and confirmed 0% for it (it isn't serving at
     all): report the failed deploy
     (`gh run view <run id> --log-failed | tail -200` and the hints under Error
     Handling). There is nothing to smoke or roll back. Run
     `scripts/smoke.py production --abandon --record-id <id>`. Stop.
   - Split traffic, or traffic you can't read: do NOT abandon. Users are on
     `<REVISION>` in part (the kit's build.digest would FAIL a split
     anyway). Stop and report it to the owner with the traffic lines; the
     owner decides.

7. **Smoke the deploy**: `scripts/smoke.py production --tag <TAG> --record-id <id> --expect-revision <REVISION>`
   (an agent runs it in the background). It replaces hand-run health curls.
   A re-run is the command its `NEXT` lines print; where they print none,
   this one again, `--record-id` included. Exit codes:
   - 0: report.
   - 2: fix the cause and re-run; the deploy is "not verified" until a run
     finishes.
   - 3: re-run once when the cause clears; never a reason to roll back. When it
     says `SUPERSEDED`, another deploy took over during the run: report that,
     with no incident and no rollback, and smoke what serves with its own tag.
   - 1: do exactly what its `NEXT` lines say, and quote that instruction
     verbatim to the user. With `--report-only`, report the failure with the
     command and do nothing else. The one exception is below, so **check
     "Database limit" before starting any clock the `NEXT` lines ask for**.

   **Database limit.** parcel's Neon database is at or near its plan limit (the
   owner, 2026-12-24). A smoke failure from that limit is **not** rolled back:
   the previous revision uses the same database. The clients and the smoke see
   only what any database outage gives (`503 {"status":"unavailable"}` from
   `/health/ready`, `500` `internal server error` from the API), so on every
   production exit 1 read the service's log from the time the failed smoke run
   started (the confirmation re-run's lines fall in the same window):

   `gcloud logging read 'resource.type=cloud_run_revision AND resource.labels.service_name=parcel AND resource.labels.revision_name=<REVISION> AND timestamp>="<run start, RFC 3339 UTC>"' --project projects-413401 --limit=1000`

   No level filter: a refused sign-in is logged at `INFO` (`sign-in refused`),
   and the two codes can be on a `WARNING` line. Read
   every line, not only those with the two codes. If it returns 1000, there may
   be more: narrow the time or raise `--limit` until it returns fewer.

   **The rollback is held** when that finds `database error SQLSTATE 53000
   (insufficient resources)` (a plan quota) or `database error SQLSTATE 53100
   (insufficient resources)` (storage), every `FAIL` is one the database can
   explain (`health.ready`, `signin.session`, `signin.cli`, `mcp.whoami`,
   `write.page`, `cleanup.page`, `cleanup.session`), and no line in the window
   shows another cause for one of them (another SQLSTATE, a
   blob storage error, a refused sign-in or token). Timeouts and
   `database error (no SQLSTATE)` beside the two codes don't count as another
   cause. Then, whether or not parcel is safe alone:
   - still run the confirmation re-run the `NEXT` lines ask for;
   - start no clock and never run `wake`: once an incident is open, run
     `scripts/smoke.py production --incident <incident id> stopped`. If a
     clock is already running, stop it first;
   - report the failure and the log line, and say that nothing has been or will
     be rolled back without the owner, in place of any `Rolling back at` or
     `I'll alert again` line. Ask the owner to check Neon's console: the two
     codes can mean other resource errors too (a full temporary disk, say),
     which a new release can cause;
   - end the turn and wait for the owner, however long that takes. A rollback
     after this is theirs to decide.

   Any `FAIL` without those codes follows the normal rule, `53300 (too many
   connections)` included, and so do `database ping timed out`, `timed out
   waiting for a pool connection` and `database error (no SQLSTATE)` on their
   own (put them in the report). Log lines can arrive late: if a clock is
   running, run the query again before `wake`. If the query itself fails, say
   so in the report; the normal rule applies. (Neon is reported to send these
   two codes; parcel hasn't hit either.)

8. **Report result**:
   - Image tag deployed
   - Whether the report lists `signin.cli`. It and its two controls
     (`signin.control.*`) run only on a tag at or after `CLI_SINCE` in
     `scripts/smoke.py`. **For the first release that takes a command line's
     token, a pass without `signin.cli` in the report doesn't count:** say so, and
     that the tag is earlier than `CLI_SINCE`, which is then to be corrected.
   - Whether the report lists `PASS anon.embed`, which runs only on a tag at or
     after `EMBED_SINCE` in `scripts/smoke.py`. **For the first release with
     `/embed`, a pass without it doesn't count:** say so, and that `EMBED_SINCE`
     is to be set to that release's tag (`deploy/README.md`, "CI and deploys").
   - New Cloud Run revision name
   - The smoke's `RESULT` lines and its JSON path, as the kit prints it (in
     `~/.local/state/slsmoke/parcel/`)
   - After the rollback the `NEXT` lines print (their step 8), run
     `scripts/smoke.py production --incident <incident id> rolled-back` first,
     and report `ROLLED BACK` only once it succeeds (step 8.3).
   - A rollback the owner orders, on an incident that is `alerting` or
     `discussing`: run
     `scripts/smoke.py production --incident <incident id> rolling-back` before
     it, and follow the steps it prints. If it was already run by hand, smoke
     the restored release first, as the kit's step 8.2 does (the target's tag,
     its revision as the expected one, `--no-feature`). If that exits 3 because
     slauth didn't answer, wait 5 minutes, run it once more and go by the second
     result. Run `rolled-back` only after exit 0 (it checks what serves, not
     that a smoke ran); after anything else run `stopped` and report. On a
     `stopped` incident the kit records no rollback: report what the owner had
     done and the smoke of it.

The convention: https://github.com/stridelabs-ai/slauth/blob/main/docs/smoke-convention.md

## Error Handling

- If `gh` CLI is not authenticated, inform the user to run `gh auth login`.
- If the image tag doesn't exist in Artifact Registry, suggest `/deploy:build` first.
- If the `deploy.yml` run fails, link the Actions URL and show
  `--log-failed` output; common causes are:
  - The GitHub → GCP auth step failing: the repo variables `GCP_WIF_PROVIDER`
    / `GCP_CI_SA` (`parcel-ci-prod`) or that account's
    `roles/iam.workloadIdentityUser` binding for `charliek/parcel` (see
    `deploy/README.md`, "CI and deploys").
  - A `secretKeyRef` in `deploy/cloud-run-service.yaml` naming a secret
    without a per-secret accessor binding to `parcel-prod` → the container
    fails at startup with `PERMISSION_DENIED`. Add the binding (never a
    project-wide role) and redeploy.
  - The `parcel-migrate` Cloud Run job failing: read its logs with
    `gcloud logging read 'resource.type=cloud_run_job AND resource.labels.job_name=parcel-migrate' --project projects-413401 --limit=50`.
    It uses the direct (non-pooled) Neon URL, `prod-parcel-database-url-direct`.
    A failed job ends the deploy before the service is touched. The reason is the
    line that begins `Error: running database migrations`, which has no severity, so
    don't filter by one. While it names the migration (`while executing migration
    10:`), that migration changed nothing: with `SQLSTATE 55P03` it gave up waiting
    for a lock, so deploy again. A line that names none (`while executing
    migrations:`) can also come from after the commit, when only the duration was to
    be noted: deploying again then finds it applied. `53000` or `53100` with either
    may be Neon's plan limit ("Database limit", step 7): report it and wait for the
    owner.
- If the smoke's `health` checks fail after the workflow reports success, suggest
  `gcloud logging read 'resource.type=cloud_run_revision AND resource.labels.service_name=parcel AND (severity>=ERROR OR jsonPayload.level="ERROR")' --project projects-413401 --limit=50` and inspect the latest revision.
  A 5xx's `response failed` line names no path: the `finished processing
  request` line with the same `jsonPayload.requestId` does. (Releases up to
  `v2026.12.19` log `jsonPayload.level` and no `severity`, and have the path on
  the failed line itself, in `jsonPayload.span.path`.)
  `/health/ready` pings the DB, so a 503 there means the migrate job succeeded
  but the service can't reach Neon's pooler, or Neon is at its plan limit
  ("Database limit", step 7).
- If the smoke exits 2 for a missing or wrong-mode `smoke-users.toml`, the kit
  prints the fix. Only the owner creates that file (`deploy/README.md`, "Smoke").
- If `signin.cli` fails at slauth (an unknown client or redirect, or
  `invalid_target`), slauth's registry lacks `parcel-cli` or parcel's API
  resource for that environment. If slauth issues the token and parcel answers
  401 or 403, check `AUTH_SLAUTH_CLI_CLIENT_ID` and `_AUDIENCE` on the service
  (`deploy/cloud-run-service.yaml`).
