# Deploying to LeptosKit Cloud

Verily runs on [LeptosKit Cloud](https://leptoskit.dev/guide/41-leptoskit-cloud.html)
as the project `verily`. Pushing a stable release tag to `main` deploys its
exact commit to the `production` environment through the project's pinned
LeptosKit CLI. Store uploads stay on the separate [release workflow](../.github/workflows/release.yml)
and its policy.

## What a release does

1. A push of a strict `vX.Y.Z` tag starts the [deploy workflow](../.github/workflows/deploy.yml).
   The tag must be a protected ref on `main`, point at the exact commit the
   workflow checks out, and be the newest stable release tag on `main`.
2. The `preflight` job runs without a GitHub environment or any secret. It
   refuses the release unless all of these are true:
   - the tag is a protected tag (`github.ref_protected`), matches
     `vMAJOR.MINOR.PATCH` with no pre-release or other suffix, and resolves to
     the exact workflow commit;
   - that commit is an ancestor of `origin/main`;
   - no newer stable tag is merged into `main`;
   - the latest `ci` push run on `main` for that exact commit completed
     successfully;
   - `[app].version` in [`leptoskit.toml`](../leptoskit.toml) matches the tag;
   - `[cloud]` names the `verily` project, does not redirect the hosted cloud,
     and keeps `production` awake with `min >= 1` and `sleep = "never"`;
   - `.leptoskitignore` excludes `.env.example` and the public `.pem` fixtures
     under `verily_verification/tests/key_attestation/vectors/`.
3. Only after every check passes does the `deploy` job enter the `production`
   GitHub environment and run on the serialized `deploy-production`
   concurrency group. It checks out the same commit, rechecks that the tag is
   still the newest stable tag on `main` before using credentials, installs the
   CLI version the workspace pins (`leptoskit_cli` 0.5.2), refuses an empty
   `LEPTOSKIT_CLOUD_TOKEN`, and runs:

   ```sh
   lk cloud deploy --project verily --environment production
   ```

4. LeptosKit Cloud builds the [`Dockerfile`](../Dockerfile), applies the
   database migrations as the new version starts, and moves traffic once
   `/readyz` answers. A failed build or startup leaves the previous deployment
   serving and turns this workflow run red.

## Prerequisites

The workflow fails closed until these exist. Setting them up is a reviewed
repository or Cloud change, never part of a release deploy.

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

### Repository configuration

The release commit must contain:

- A `[cloud]` table in [`leptoskit.toml`](../leptoskit.toml) linked to the
  `verily` project, with production kept awake because the proof jobs run in
  the server. The current tree has no `[cloud]` table yet; add it in a
  reviewed change before cutting the first production release:

  ```toml
  [cloud]
  project = "verily"

  [cloud.database]
  size = "shared"

  [cloud.environments.production]
  size = "l"
  min = 1
  max = 1
  sleep = "never"
  ```

- A `.leptoskitignore` file at the repository root. `lk cloud deploy` refuses
  to pack files named like secrets, and Verily tracks public test fixtures and
  the example environment file that match those names. Exclude at least:

  ```gitignore
  .env.example
  verily_verification/tests/key_attestation/vectors/
  programs/
  ```

- `[app].version` set to the release version, with no leading `v`. The tag
  `vX.Y.Z` must match it exactly.

### Cloud readiness

- The LeptosKit Cloud project `verily` and its `production` environment must
  already exist. Do not provision them from a release workflow.
- Production secrets must already be set in the Cloud environment: the core
  runtime, B2, sign-in mail, receipt signing, and webhook signing values. See
  [Backblaze setup](evidence-storage.md) for evidence storage. Rewards stay
  disabled until their custody and chain settings are configured.
- The cluster needs PostGIS available for Verily's Postgres migrations.
  `leptoskit_cli` 0.5.2 tells Cloud which extensions the migrations create so
  Cloud can prepare them before the app starts.
- The server must read the cloud-provided origin, database pool limit, and
  client-address header (`LEPTOSKIT_PUBLIC_ORIGIN`,
  `LEPTOSKIT_DB_MAX_CONNECTIONS`, `cf-connecting-ip`), or the equivalent
  settings must be configured explicitly. Otherwise release startup fails
  closed requiring `VERILY_AUTH_ORIGIN`.

## Failure and rollback

Preflight rejects non-release tags, unprotected tags, commits off `main`,
stale tags, missing CI success, and missing repository configuration before
any environment secret is used. A second release waits for the running one
instead of cancelling it. Roll back from the Cloud console or with
`lk cloud rollback <number>`; the database stays as it is, so revert the
commit too.

## Store releases

The [release workflow](../.github/workflows/release.yml) keeps its existing
policy: pushing a `v*` tag uploads store drafts only when `[publish]` tables
exist in [`leptoskit.toml`](../leptoskit.toml), and submitting to review or
release stays a manual `workflow_dispatch` with `submit` enabled. Production
deploy does not change or bypass that workflow.
