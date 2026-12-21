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
   - parcel's rollback is not safe alone until it is rehearsed and
     `deploy.yml` runs carry a `run-name` naming the environment and tag
     (`deploy/README.md`, "Rollback"). The kit doesn't enforce the
     `run-name`: runs whose title doesn't match are dropped, so once the
     rehearsal date is set a missing `run-name` could print "safe alone: yes"
     on an unseen history. The `run-name` must land before that date is set.
     Until both, a production FAIL means alert, don't act. Say so rather than
     hiding it.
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

6. **However it ends, read the actual traffic:**
   `gcloud run services describe parcel --region us-central1 --project projects-413401 --format='yaml(status.traffic,status.latestReadyRevisionName)'`
   - The new revision serves 100%: run
     `scripts/smoke.py production --deployed --tag <TAG> --workflow-run <id> --attempt <n>`,
     then step 7. A workflow failure after traffic moved is reported
     separately, and the smoke still runs.
   - Confirmed 0% for the new revision (it isn't serving at all): report the
     failed deploy (`gh run view <id> --log-failed | tail -200` and the hints
     under Error Handling). There is nothing to smoke or roll back. Run
     `scripts/smoke.py production --abandon`. Stop.
   - Split traffic, or traffic you can't read: do NOT abandon. Users are on
     the new revision in part (the kit's build.digest would FAIL a split
     anyway). Stop and report it to the owner with the traffic lines; the
     owner decides.

7. **Smoke the deploy**: `scripts/smoke.py production --tag <TAG>` (an agent
   runs it in the background). It replaces hand-run health curls. Exit codes:
   - 0: report.
   - 2: fix the cause and re-run; the deploy is "not verified" until a run
     finishes.
   - 3: re-run once when the cause clears; never a reason to roll back.
   - 1: do exactly what its `NEXT` lines say, and quote that instruction
     verbatim to the user. With `--report-only`, report the failure with the
     command and do nothing else.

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
  but the service can't reach Neon's pooler.
- If the smoke exits 2 for a missing or wrong-mode `smoke-users.toml`, the kit
  prints the fix. Only the owner creates that file (`deploy/README.md`, "Smoke").
- If `pat.me` is `NOTRUN` with code `pat`, the token was refused and parcel
  either no longer lists it, says it is paused, or the token list couldn't be
  read. Report the printed cause. When the token is revoked or paused, the
  owner re-runs `scripts/smoke.py production --setup`.
