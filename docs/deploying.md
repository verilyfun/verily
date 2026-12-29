# Deploying to LeptosKit Cloud

Verily runs on [LeptosKit Cloud](https://leptoskit.dev/guide/41-leptoskit-cloud.html)
as the project `verily`. The tip of `main` is deployed to the `staging`
environment once its checks have passed. When you're happy with what staging
runs, you graduate that commit: it becomes a release, and publishing the release
deploys it to the `production` environment. Store uploads stay on the separate
[release workflow](../.github/workflows/release.yml) and its policy.

| What                      | Goes to    | How                                                                                                |
| ------------------------- | ---------- | -------------------------------------------------------------------------------------------------- |
| Every merge to `main`     | staging    | by itself, once `ci` has passed                                                                    |
| A commit that staging ran | production | [graduate](#graduate-a-commit-to-production) it, merge the release pull request, publish the draft |

## What a merge does

1. A push to `main` runs the [`ci`](../.github/workflows/ci.yml) workflow.
2. When every job passes, the
   [staging workflow](../.github/workflows/deploy-staging.yml) checks out the
   tip of `main` and runs `lk cloud deploy --environment staging`. It deploys
   nothing when that commit's own checks haven't passed yet, because it runs
   again once they do.
3. The cloud builds the [`Dockerfile`](../Dockerfile), starts the new version
   beside the old one, and moves traffic once `/readyz` answers.
4. The workflow gives the commit the status `staging`. Only a commit with that
   status can be released.

A deployment that fails to build or start leaves the version before it
serving, and the workflow run turns red. The cloud builds one image at a time.

Not every merge gets a deployment of its own. A new merge cancels the `ci` run
of the one before it, so while merges arrive faster than `ci` finishes, staging
waits for a pause and then gets them all at once. To deploy the tip of `main`
again, run the staging workflow by hand from the repository's Actions tab. It
refuses a commit whose checks haven't passed. Running `ci` by hand on `main`
cancels the merge's own run, and only that one counts here. Rerun it from the
Actions tab, and staging follows when it passes.

Both environments run the same image and settings, each with its own secrets,
database and bucket.

## Graduate a commit to production

1. Run the [graduate workflow](../.github/workflows/graduate.yml) from the
   repository's Actions tab, on `main`. It takes the newest commit that staging
   ran, or the one you name.
2. Merge the release pull request it opens. It only sets the version, the build
   number of the phone apps and the notes, and goes into a `release/vX.Y.Z`
   branch, not into `main`.
3. Wait for the draft on the repository's Releases page. It appears once the
   [release workflow](../.github/workflows/release.yml) has run on the new tag.
4. Publish the draft. That deploys it to production.

`main` moves on in the meantime. Whatever is merged after the commit you
graduated goes to staging as usual and waits for the next release.

[monochange](https://monochange.dev/book/guide/16-frozen-release-cuts) makes the
release, with the settings in [`monochange.toml`](../monochange.toml). It calls
this a frozen release cut.

- **The notes** come from the titles of the pull requests merged since the last
  release: `feat` makes a minor release, `fix`, `perf` and `revert` a patch. A
  breaking change of any kind, as in `refactor(api)!:`, makes a minor release.
  Other kinds are left out. The first release has no titles: its notes say "The
  first release", beside the changesets that are on `main` by then.
- **A pull request can bring its own note**, as a
  [changeset](https://monochange.dev/book/guide/06-release-planning) for
  `verily_kit` in `.changeset/`. It stands in for the title. A change to the
  native Android app [must bring one](solana-dapp-store.md#declaring-native-changes),
  with a `major` bump. A changeset stays on `main` until the sync below is
  merged. The next release leaves out the ones that the last release used, also
  under a new name. Keep other Markdown files out of `.changeset/`, a README too:
  monochange refuses them, and then no release can be made.
- **While the version is 0.x**, `major` raises the middle number, as in 0.2.0,
  and everything else the last one, as in 0.1.1.
- **To change your mind before the merge**, close the pull request and delete
  its `release/` branch, or run the workflow again with "Replace the open release
  pull request" to take a newer commit.
- **A second pull request**, "sync", brings the version, the build number and the
  changelog back to `main`. Merge it like any other. The next release works
  without it too, but `main` shows the old version until then.
- **Update monochange before the second release**, better before the first.
  Version 0.27.1 leaves the build number behind: the checks refuse its sync pull
  request, and the next release repeats the number and is refused too. Set
  `MONOCHANGE_VERSION` in the graduate workflow to the first version with
  [this fix](https://github.com/monochange/monochange/pull/1053).
- **The monochange app writes** the commits of both pull requests. They are signed
  by GitHub as `monochange[bot]`, the one exception to the rule that Ifiok alone
  authors commits.
- **Never put a fix on a `release/` branch.** Merge it to `main`, let staging run
  it, and graduate that commit.

[`tool/release_source.sh`](../tool/release_source.sh) keeps a release honest. A
release commit never lands on `main`, so the script compares it with the commit
of `main` it was cut from, and refuses it when anything but the version, the
build number, the notes and monochange's record differs. It also refuses a build
number that an earlier release has, because the app stores do.

## What a release does

Two trusted signals authorize production: the `release` workflow completes for
the tag, and a stable GitHub release is published for that tag. They may arrive
in either order. The graduate workflow takes care of both. Pushing a tag on a
commit of `main` by hand and publishing a release for it works as well.

1. Pushing a strict `vX.Y.Z` tag runs the [release workflow](../.github/workflows/release.yml).
   The graduate workflow starts it itself, because a tag pushed by a workflow
   starts nothing. The release workflow remains a no-op for stores when
   `[publish]` tables are absent, so its success alone never authorizes
   production.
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
   `.github/workflows/release.yml`, ran for the tag and completed successfully;
   the tag and supplied commit SHA match; the current git tag points at that
   exact commit; the commit is on `main` or a release cut of a commit on `main`;
   the tag is the newest stable release; a published, non-prerelease GitHub
   release matches the tag and is the latest published release; `[app].version`
   at that commit matches the tag; CI passed on the commit of `main` whose code
   it ships, and staging ran it; and the pack/Cloud configuration is present.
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

Two versions share the database for a short time in every rollout, so a
migration must keep the version before it working. Remove a column or table
one deployment after the code stops using it.

[`leptoskit.toml`](../leptoskit.toml) has the `[cloud]` table linking the
`verily` project and keeping production awake for its in-server job worker.
[`.leptoskitignore`](../.leptoskitignore) excludes public test certificates
and the example environment file while preserving every Dockerfile build
input.

## Prerequisites

Setting these up is a reviewed repository or Cloud change, never part of a
release deploy.

### Release evidence

- [Graduate](#graduate-a-commit-to-production) a commit, or push the stable
  `vX.Y.Z` tag on a `main` commit and publish a stable (non-draft,
  non-prerelease) GitHub release for that exact tag. Either way CI must have
  passed on the commit of `main`, and staging must have run it.
- The [monochange GitHub App](https://monochange.dev/book/guide/github-app) must
  be installed on the repository. It opens the release pull requests.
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

### The project and its database

The LeptosKit Cloud project `verily` and both environments must already exist.
Don't provision them from a workflow:

```sh
lk cloud project create verily
lk cloud env create staging --project verily
```

The migrations need PostGIS, which an environment's own database role isn't
allowed to create. The cluster's Postgres image has to offer it. From
`leptoskit_cli` 0.5.2, `lk cloud deploy` tells the cloud which extensions the
migrations create, and the cloud creates them in the schema `extensions` before
the app starts.

### Repository protections and credentials

- Two GitHub environments, `staging` and `production`, each need a deploy token
  of their own. Create both environments, and let only the `main` branch use
  them. Then make the tokens:

  ```sh
  lk cloud token create github-verily-staging --project verily --scope deploy
  lk cloud token create github-verily-deploy --project verily --scope deploy
  ```

  Each command shows its token once. Save the first as the secret
  `LEPTOSKIT_CLOUD_TOKEN` of the GitHub environment `staging`, and the second
  under the same name in `production`.

  A deploy token covers the whole `verily` cloud project, because the cloud
  can't limit one to a single environment. So the staging token could deploy
  production too. Guard it just as well, and never remove the `main` limit from
  the `staging` environment: any branch can carry its own copy of a workflow.

  A token expires after 90 days unless `--expires` says otherwise. A run fails
  when its token has expired, and the live version keeps running. The production
  workflow refuses an empty secret and never exposes it to preflight,
  validation, or dispatcher jobs.
- Protect `main` and release tags with repository rulesets when available; the
  workflow does not require a ruleset to be present, but it validates the exact
  tag, `main` ancestry, published release, CI result, and current refs on every
  run.

### Secrets

Set each one with `lk cloud secret set <NAME> --environment <environment>`,
which reads the value from standard input. Always name the environment: without
it, `lk cloud` changes production. A change applies at the next deployment.
Never reuse a development value, and use different values in staging and
production.

| Secret                               | Needed | What it is                                                                   |
| ------------------------------------ | ------ | ---------------------------------------------------------------------------- |
| `AUTH_ENCRYPTION_KEYS`               | Yes    | `<id>:<key>`, where the key is 32 random bytes in unpadded base64url         |
| `VERILY_ABUSE_RISK_SALT`             | Yes    | 32 random bytes in base64                                                    |
| `VERILY_WEBHOOK_SIGNING_MASTER_KEY`  | Yes    | 32 random bytes in base64. Replacing it breaks every App's webhook signature |
| `VERILY_RECEIPT_SIGNING_PRIVATE_KEY` | Yes    | 32 random bytes in unpadded base64url. Without it no receipt is signed       |
| `VERILY_B2_ENDPOINT`                 | Yes    | See [Backblaze setup](evidence-storage.md)                                   |
| `VERILY_B2_REGION`                   | Yes    | See [Backblaze setup](evidence-storage.md)                                   |
| `VERILY_B2_BUCKET`                   | Yes    | One private, versioned bucket for each environment                           |
| `VERILY_B2_KEY_ID`                   | Yes    | A key for that bucket alone                                                  |
| `VERILY_B2_APPLICATION_KEY`          | Yes    | A key for that bucket alone                                                  |
| `VERILY_RESEND_API_KEY`              | Yes    | Sends the sign-in codes. The server stops at startup without it              |
| `VERILY_GOOGLE_CLIENT_ID`            | No     | Adds Google sign-in, together with the next one                              |
| `VERILY_GOOGLE_CLIENT_SECRET`        | No     | Adds Google sign-in, together with the one before                            |

Sign-in mail comes from `Verily <no-reply@verily.fun>`, so verify that domain
with Resend, or set another sender:
`lk cloud var set VERILY_AUTH_EMAIL_FROM "Verily <hello@example.com>" --environment staging`,
and the same for production.

`monosecret.toml` declares the optional ones, for AI verification, device
attestation and rewards.

**Leave rewards off for now.** Without `VERILY_REWARD_ESCROW_MODE` they are off.
Funding, paying out, ending early and taking a refund haven't been run on
devnet yet.

These commands make the generated values for one environment. They never print
one. Run them once for `staging` and once for `production`, and check first with
`lk cloud secret list --environment <environment>` that none is set yet. A
second run replaces the keys: the server can no longer read what the old ones
encrypted, and every App's webhook signature breaks.

```sh
environment=staging

base64url() { openssl rand -base64 32 | tr '+/' '-_' | tr -d '=\n'; }

printf '%s:%s' "$(date +%Y-%m)" "$(base64url)" |
  lk cloud secret set AUTH_ENCRYPTION_KEYS --environment "$environment"
base64url |
  lk cloud secret set VERILY_RECEIPT_SIGNING_PRIVATE_KEY --environment "$environment"
openssl rand -base64 32 | tr -d '\n' |
  lk cloud secret set VERILY_ABUSE_RISK_SALT --environment "$environment"
openssl rand -base64 32 | tr -d '\n' |
  lk cloud secret set VERILY_WEBHOOK_SIGNING_MASTER_KEY --environment "$environment"
```

### Settings the cloud provides

The cloud sets `DATABASE_URL`, `PORT` and its own `LEPTOSKIT_` names, and
refuses an attempt to set them. The server listens on the image's `VERILY_PORT`,
not on `PORT`, while the cloud sends traffic to `[serve].port` in
[`leptoskit.toml`](../leptoskit.toml). Keep the two the same, or the deployment
never becomes ready. `verily_backend::Hosting` reads these:

| Name                           | What Verily uses it for                                                               |
| ------------------------------ | ------------------------------------------------------------------------------------- |
| `LEPTOSKIT_DEPLOYMENT`         | Knowing that the cloud started the process                                            |
| `LEPTOSKIT_PUBLIC_ORIGIN`      | The origin for sign-in, OAuth and MCP, unless `VERILY_AUTH_ORIGIN` is set             |
| `LEPTOSKIT_DB_MAX_CONNECTIONS` | The size of the database pool                                                         |
| `cf-connecting-ip` (header)    | Each client's address for rate limits, unless `[auth].client_ip_header` names another |

## Use a domain

```sh
lk cloud domain add app.verily.fun --environment production
lk cloud domain verify app.verily.fun --environment production
```

The first command prints the DNS records to publish. The first verified domain
becomes the public origin at the next deployment, and the sign-in address
changes with it. Passkeys belong to the domain they were made on. So attach the
domain, or set `VERILY_AUTH_ORIGIN` with
`lk cloud var set VERILY_AUTH_ORIGIN <origin> --environment production`, before
real people sign up. Then add its Google redirect URL. Build the phone apps with
it as `VERILY_API_ORIGIN`, and add it to `[native.plugin-options.http].origins`
in [`leptoskit.toml`](../leptoskit.toml), or their requests are refused.

## Failure and rollback

Validation rejects non-release tags, missing or deleted tag refs, moved tags,
commits that are neither on `main` nor a release cut of it, code that staging
never ran, stale tags, old-tag replays, unpublished/draft/prerelease releases,
non-latest releases, missing CI success, failed release workflow runs, and
missing repository configuration before any environment secret is used. The deploy job rechecks current refs and tags from the trusted main
validation script immediately before deployment, so a release superseded while
queued cannot deploy over a newer one. A duplicate concurrent or replayed
release skips deployment after a successful deploy step for that exact tag and
commit; a failed prior deploy step does not block a retry. Roll back from the
Cloud console or with `lk cloud rollback <number> --environment production`; the
database stays as it is, so revert the commit too.

## Look after it

Name the environment every time. Without it, `lk cloud` acts on production.

| To                       | Run                                                      |
| ------------------------ | -------------------------------------------------------- |
| See whether it is ready  | `lk cloud status --environment <environment>`            |
| Read its logs            | `lk cloud logs --follow --environment <environment>`     |
| List deployments         | `lk cloud deployments --environment <environment>`       |
| Return to an earlier one | `lk cloud rollback <number> --environment <environment>` |
| Back up the database     | `lk cloud db backup --environment <environment>`         |
| See the cost of a change | `lk cloud estimate --environment <environment>`          |

The cloud schedules no backup of a shared database. Take one before a risky
migration. `lk cloud db restore --environment <environment>` brings PostGIS back
as well.

## Limits to know

- The container's disk is read-only except for 128 MiB of `/tmp`. Proofs live
  in Backblaze B2, never on that disk. Verily replays a local check on proofs
  up to 112 MiB, one at a time.
- `lk cloud deploy` refuses to upload files named like secrets.
  [`.leptoskitignore`](../.leptoskitignore) names the public test certificates
  and the example environment file that it would otherwise stop at.
- Production keeps one replica awake (`min = 1`, `sleep = "never"`), because the
  background jobs that check proofs run inside the server. Staging sleeps when
  idle, so its jobs run only while somebody uses it.

## Store releases

The [release workflow](../.github/workflows/release.yml) keeps its existing
policy: pushing a `v*` tag uploads store drafts only when `[publish]` tables
exist in [`leptoskit.toml`](../leptoskit.toml), and submitting to review or
release stays a manual `workflow_dispatch` with `submit` enabled. Production
deploy does not change or bypass that workflow.

Publishing a release also builds the signed phone apps, for a graduated release
too. [`ios-store.yml`](../.github/workflows/ios-store.yml) and
[`android-store.yml`](../.github/workflows/android-store.yml) ask `main`'s copy
of `tool/release_source.sh` whose code the release ships before they run
anything from it, and require that the
[signing check](../.github/workflows/signing-readiness.yml) passed on that commit
of `main`. They sign the apps and send nothing to a store. The signed Android
bundle stays with its run for 7 days, and because this repository is public,
anyone signed in to GitHub can download it.
