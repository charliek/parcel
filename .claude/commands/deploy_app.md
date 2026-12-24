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
     `scripts/smoke.py production --abandon`.

5. **Dispatch, then watch that exact run.** Before dispatching, list the
   `deploy.yml` dispatch run ids:
   `gh run list --workflow=deploy.yml --event workflow_dispatch -L 20 --json databaseId,createdAt,status`
   - `gh workflow run deploy.yml --ref main -f environment=production -f image_tag=<TAG>`
   - Poll the same list until a new id appears. Exactly one new id is the
     run. Zero after a minute, or more than one: stop and ask the owner
     (another dispatch raced). Never "the newest run".
   - `gh run watch <id> --exit-status`
   - After it ends, get the attempt for `--attempt`:
     `gh api repos/charliek/parcel/actions/runs/<id> --jq .run_attempt`
     (gh 2.45 here lacks the `attempt` field in `gh run list`).

6. **However it ends, name the revision the run made, then read the actual
   traffic.** `gcloud run services replace` prints no revision name, so read
   it back:
   - the run's window: `gh run view <id> --json createdAt,updatedAt`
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
     `scripts/smoke.py production --abandon` and report that the deploy put
     nothing new in service. Otherwise stop: report the traffic lines and the
     owner decides. Stop either way.
   - `<REVISION>` serves 100%: run
     `scripts/smoke.py production --deployed --tag <TAG> --expect-revision <REVISION> --workflow-run <id> --attempt <n>`,
     then step 7. A workflow failure after traffic moved is reported
     separately, and the smoke still runs.
   - `<REVISION>` served, but what serves now is the record's serving revision
     (the one `--record` printed): someone moved traffic back. Run neither
     `--superseded` nor `--abandon` (the kit refuses the first here); report it
     and the owner decides. Stop.
   - `<REVISION>` served, but a newer revision serves now, or `--deployed` is refused for that reason: another deploy replaced
     it. Run `scripts/smoke.py production --superseded --tag <TAG> --expect-revision <REVISION>`,
     which closes the record, never smoked, and releases the deploy lock.
     Report it, and tell the user what serves. Stop.
   - `<REVISION>` never served, and confirmed 0% for it (it isn't serving at
     all): report the failed deploy
     (`gh run view <id> --log-failed | tail -200` and the hints under Error
     Handling). There is nothing to smoke or roll back. Run
     `scripts/smoke.py production --abandon`. Stop.
   - Split traffic, or traffic you can't read: do NOT abandon. Users are on
     `<REVISION>` in part (the kit's build.digest would FAIL a split
     anyway). Stop and report it to the owner with the traffic lines; the
     owner decides.

7. **Smoke the deploy**: `scripts/smoke.py production --tag <TAG> --expect-revision <REVISION>`
   (an agent runs it in the background). It replaces hand-run health curls.
   Exit codes:
   - 0: report.
   - 2: fix the cause and re-run; the deploy is "not verified" until a run
     finishes.
   - 3: re-run once when the cause clears; never a reason to roll back. When it
     says `SUPERSEDED`, another deploy took over during the run: report that,
     with no incident and no rollback, and smoke what serves with its own tag.
   - 1: do exactly what its `NEXT` lines say, and quote that instruction
     verbatim to the user. With `--report-only`, report the failure with the
     command and do nothing else. The one exception is below.

   **Database limit.** parcel's Neon database is at or near its plan limit (the
   owner, 2026-12-24). A failure that limit causes is **not** a reason to roll
   back: the previous revision uses the same database. The clients and the
   smoke see only what any database outage gives: `503 {"status":"unavailable"}`
   from `/health/ready` and `500` `internal server error` from the API. The
   server's log tells them apart:

   `gcloud logging read 'resource.type=cloud_run_revision AND resource.labels.service_name=parcel AND resource.labels.revision_name=<REVISION> AND "SQLSTATE"' --project projects-413401 --freshness=1h --limit=20`

   **It is the limit only when the owner says Neon's console shows it
   reached.** The sign to ask them is `database error SQLSTATE 53000
   (insufficient resources)` (a plan quota) or `53100 (insufficient resources)`
   (storage) in the lines behind the failure (`readiness check failed`,
   `internal error`, `recording sign-in failed` for `signin.session`, `MCP tool
   failed`, `content request failed`): put the line in the report and ask. A
   code alone isn't proof, since other resource errors send both (a full
   temporary disk, say), and a new release can cause those. (Neon is reported
   to send these codes; parcel hasn't hit either.) Until the owner confirms, it
   is any other `FAIL`. Once they do, and every `FAIL` is one the limit
   explains (only `health.ready`, `signin.session`, `mcp.whoami`, `pat.me`,
   `write.page` and the cleanups `cleanup.page` and `cleanup.session` can be,
   and not one whose log line shows another error):
   - report the failure, the log line and that nothing is being rolled back;
   - if the `NEXT` lines had you open an incident, start no clock: run
     `scripts/smoke.py production --incident <incident id> stopped`.

   Any other `FAIL` follows the rule, `53300 (too many connections)` included.
   So do `database ping timed out`, `timed out waiting for a pool connection`
   and `database error (no SQLSTATE)` on their own, which don't show the cause:
   put them in the report.

8. **Report result**:
   - Image tag deployed
   - New Cloud Run revision name
   - The smoke's `RESULT` lines and its JSON path (`.smoke/...` in the main
     checkout)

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
    `gcloud logging read 'resource.type=cloud_run_job AND resource.labels.job_name=parcel-migrate' --limit=50`.
    It uses the direct (non-pooled) Neon URL, `prod-parcel-database-url-direct`.
- If the smoke's `health` checks fail after the workflow reports success, suggest
  `gcloud logging read 'resource.type=cloud_run_revision AND resource.labels.service_name=parcel AND severity>=ERROR' --limit=50` and inspect the latest revision.
  `/health/ready` pings the DB, so a 503 there means the migrate job succeeded
  but the service can't reach Neon's pooler, or Neon is at its plan limit
  ("Database limit", step 7).
- If the smoke exits 2 for a missing or wrong-mode `smoke-users.toml`, the kit
  prints the fix. Only the owner creates that file (`deploy/README.md`, "Smoke").
- If `pat.me` is `NOTRUN` with code `pat`, the token was refused and parcel
  either no longer lists it, says it is paused, or the token list couldn't be
  read. Report the printed cause. When the token is revoked or paused, the
  owner re-runs `scripts/smoke.py production --setup`.
