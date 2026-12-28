# Deploying to LeptosKit Cloud

Verily runs on [LeptosKit Cloud](https://leptoskit.dev/guide/41-leptoskit-cloud.html)
as the project `verily`. Pushing a protected stable `vX.Y.Z` tag on `main`
deploys its exact commit to the `production` environment through the project's
pinned LeptosKit CLI. Store uploads stay on the separate
[release workflow](../.github/workflows/release.yml) and its policy.

## What a release does

1. Pushing a strict `vX.Y.Z` tag starts the
   [deploy workflow](../.github/workflows/deploy.yml). The tag must be a
   protected ref on `main`, resolve to the exact workflow commit, and be the
   newest stable release tag on `main`.
2. The `preflight` job runs without a GitHub environment or secret. It runs
   [`tool/check_release.sh`](../tool/check_release.sh), which refuses a
   non-release tag, an unprotected tag, a commit off `main`, a stale tag, a
   missing or failed CI push run on that exact commit, or missing Cloud/pack
   prerequisites.
3. Only after preflight passes does the `deploy` job enter the `production`
   environment and the serialized `deploy-production` concurrency group. It
   checks out the same commit, installs the pinned CLI (`leptoskit_cli` 0.5.2),
   refreshes `origin/main` and tags, and runs `tool/check_release.sh --skip-ci`
   immediately before reading `LEPTOSKIT_CLOUD_TOKEN`. It refuses an empty
   token before running:

   ```sh
   lk cloud deploy --project verily --environment production
   ```

4. LeptosKit Cloud builds the [`Dockerfile`](../Dockerfile), applies the
   database migrations as the new version starts, and moves traffic once
   `/readyz` answers. A failed build or startup leaves the previous deployment
   serving and turns the workflow run red.

[`leptoskit.toml`](../leptoskit.toml) has the `[cloud]` table that links the
`verily` project and keeps production awake for its in-server job worker.
[`.leptoskitignore`](../.leptoskitignore) keeps public test certificates and
the example environment file out of the upload while preserving every
Dockerfile build input.

## Prerequisites

Setting these up is a reviewed repository or Cloud change, never part of a
release deploy.

### Repository protections

- Protect `main` with the required checks and reviews needed for release
  commits.
- Protect release tags with a ruleset that allows creating, updating and
  deleting `v*` tags only from trusted maintainers, so `github.ref_protected`
  is true for release tags and a tag cannot be moved to another commit.
- Restrict the `production` GitHub environment to the protected release tag
  refs that may deploy from this workflow, and keep its secret
  `LEPTOSKIT_CLOUD_TOKEN` scoped to that environment. The token belongs to the
  `verily` cloud project alone and needs only the `deploy` scope:

  ```sh
  lk cloud token create github-verily-deploy --scope deploy
  ```

  Save the value as the `production` environment secret
  `LEPTOSKIT_CLOUD_TOKEN`. The workflow refuses an empty secret and never
  exposes it to the preflight job.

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

Preflight rejects non-release tags, unprotected tags, commits off `main`,
stale tags, old-tag replays, missing CI success, and missing repository
configuration before any environment secret is used. The deploy job repeats
the current-ref check after fetching tags and `origin/main` so a tag superseded
while queued cannot deploy over a newer release. A second release waits for
the running one instead of cancelling it. Roll back from the Cloud console or
with `lk cloud rollback <number>`; the database stays as it is, so revert the
commit too.

## Store releases

The [release workflow](../.github/workflows/release.yml) keeps its existing
policy: pushing a `v*` tag uploads store drafts only when `[publish]` tables
exist in [`leptoskit.toml`](../leptoskit.toml), and submitting to review or
release stays a manual `workflow_dispatch` with `submit` enabled. Production
deploy does not change or bypass that workflow.
