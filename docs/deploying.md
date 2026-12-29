# Deploying to LeptosKit Cloud

Verily runs on [LeptosKit Cloud](https://leptoskit.dev/guide/41-leptoskit-cloud.html)
as the project `verily`. A published stable `vX.Y.Z` GitHub release whose tag
points at an exact commit on `main` is deployed to the `production` environment
through the project's pinned LeptosKit CLI. Store uploads stay on the separate
[release workflow](../.github/workflows/release.yml) and its policy.

## What a release does

Two trusted signals authorize production: the `release` workflow completes for
a tag push, and a stable GitHub release is published for that tag. They may
arrive in either order.

1. Pushing a strict `vX.Y.Z` tag runs the [release workflow](../.github/workflows/release.yml).
   That workflow remains a no-op for stores when `[publish]` tables are absent,
   so its success alone never authorizes production.
2. When that tag-push workflow run completes, the
   [deploy workflow](../.github/workflows/deploy.yml) runs on `main` through
   `workflow_run`. If the GitHub release is not published yet, validation
   fails closed with no credentials.
3. Publishing the GitHub release triggers the same workflow's minimal
   `release.published` dispatcher. It checks out no repository code, holds only
   `actions: write`, and dispatches the single main-only validated path with
   the release tag and its exact commit SHA. If the tag-push workflow has not
   succeeded yet, that attempt fails closed and the later tag-push
   `workflow_run` succeeds automatically. No manual retry is needed.
4. The main-only path checks out trusted `main` and runs
   [`tool/check_release.sh`](../tool/check_release.sh). It verifies the
   release-workflow source is the same repository at
   `.github/workflows/release.yml`, from a push event, completed successfully;
   the tag and supplied commit SHA match; the current git tag points at that
   exact commit on `main`; the tag is the newest stable release on `main`; a
   published, non-prerelease GitHub release matches the tag and is the latest
   published release; `[app].version` at that commit matches the tag; CI passed
   on that exact commit; and the pack/Cloud configuration is present.
   Released source is read as git data here, not checked out or executed.
5. Only after preflight passes does the `deploy` job enter the restricted
   `production` GitHub environment. It checks out trusted `main`, installs the
   pinned CLI (`leptoskit_cli` 0.5.2), validates provenance before checking out
   the released commit, then checks out that exact validated commit. It
   refreshes `origin/main` and tags, runs the trusted main copy of the
   validation script with `--expect-head --dedupe`, and skips deployment when the
   deploy step already succeeded for the same `deploy <tag>@<commit>` release.
   Only a successful `Deploy to LeptosKit Cloud` step counts, in any attempt of
   a run of `main`'s deploy workflow, including earlier attempts of the current
   run. A matching title or green run is not enough: skipped or failed deploy
   steps and runs dispatched off `main` never block a needed deployment.
   Only a non-duplicate run reads `LEPTOSKIT_CLOUD_TOKEN` and runs:

   ```sh
   lk cloud deploy --project verily --environment production
   ```

6. LeptosKit Cloud builds the [`Dockerfile`](../Dockerfile), applies database
   migrations as the new version starts, and moves traffic once `/readyz`
   answers. A failed build or startup leaves the previous deployment serving.

Whole main deployment runs are serialized by `deploy-production` concurrency
without cancelling a rollout, so a concurrent duplicate sees the earlier
completed deploy step and skips. A failed earlier deploy step does not count as
success, so a later retry can deploy. The dispatcher uses its own concurrency
group and never waits for production. The production environment remains
restricted to deployments from `main`; no repository or environment settings
are changed by this workflow.

[`leptoskit.toml`](../leptoskit.toml) has the `[cloud]` table linking the
`verily` project and keeping production awake for its in-server job worker.
[`.leptoskitignore`](../.leptoskitignore) excludes public test certificates
and the example environment file while preserving every Dockerfile build
input.

## Prerequisites

Setting these up is a reviewed repository or Cloud change, never part of a
release deploy.

### Release evidence

- Push the stable `vX.Y.Z` tag on a `main` commit and publish a stable
  (non-draft, non-prerelease) GitHub release for that exact tag once CI has
  passed. The two events then deploy automatically in either order.
- The current tag must still point at the release commit; moving or deleting
  the tag, deleting the release, or publishing a newer stable release blocks
  an old workflow run, duplicate rerun, or stale deployment.
- Publish the GitHub release without changing the store workflow's behavior.
  `release.yml` still uploads store drafts only when `[publish]` tables exist
  and submits only through its manual `workflow_dispatch` path.
- If manual recovery is needed, dispatch the deploy workflow on `main` with
  both `release_tag` and the exact 40-character `release_sha` that the tag
  points at (`git rev-parse vX.Y.Z^{commit}`). It validates the same release
  evidence and deduplicates against prior successful deploy steps.

### Repository protections and credentials

- Keep the `production` GitHub environment restricted to the `main` branch and
  keep its secret `LEPTOSKIT_CLOUD_TOKEN` scoped to that environment. The token
  belongs to the `verily` cloud project alone and needs only the `deploy`
  scope:

  ```sh
  lk cloud token create github-verily-deploy --scope deploy
  ```

  Save the value as the `production` environment secret
  `LEPTOSKIT_CLOUD_TOKEN`. The workflow refuses an empty secret and never
  exposes it to preflight, validation, or dispatcher jobs.
- Protect `main` and release tags with repository rulesets when available; the
  workflow does not require a ruleset to be present, but it validates the exact
  tag, `main` ancestry, published release, CI result, and current refs on every
  run.

### Cloud readiness still outstanding

The release workflow and pack configuration are in place, but these operator
and application prerequisites remain outside this change:

- The LeptosKit Cloud project `verily` and its `production` environment must
  already exist; do not provision them from a release workflow.
- Production Cloud secrets must already be set for core runtime, B2 evidence
  storage ([Backblaze setup](evidence-storage.md)), sign-in mail, receipt
  signing, and webhook signing. Rewards stay disabled until their custody and
  chain settings are configured.
- The cluster must provide PostGIS for Verily's Postgres migrations.
  `leptoskit_cli` 0.5.2 declares the extensions the migrations create.
- The release server still needs its Cloud public origin and database-pool
  settings wired up or supplied explicitly. This change adds no application
  logic and does not trust arbitrary proxy headers; until that hosting
  decision is reviewed separately, startup fails closed when
  `VERILY_AUTH_ORIGIN` is missing.

## Failure and rollback

Validation rejects non-release tags, missing or deleted tag refs, moved tags,
commits off `main`, stale tags, old-tag replays, unpublished/draft/prerelease
releases, non-latest releases, missing CI success, failed release workflow
runs, and missing repository configuration before any environment secret is
used. The deploy job rechecks current refs and tags from the trusted main
validation script immediately before deployment, so a release superseded while
queued cannot deploy over a newer one. A duplicate concurrent or replayed
release skips deployment after a successful deploy step for that exact tag and
commit; a failed prior deploy step does not block a retry. Roll back from the
Cloud console or with `lk cloud rollback <number>`; the database stays as it is,
so revert the commit too.

## Store releases

The [release workflow](../.github/workflows/release.yml) keeps its existing
policy: pushing a `v*` tag uploads store drafts only when `[publish]` tables
exist in [`leptoskit.toml`](../leptoskit.toml), and submitting to review or
release stays a manual `workflow_dispatch` with `submit` enabled. Production
deploy does not change or bypass that workflow.
