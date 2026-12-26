# Deploying to LeptosKit Cloud

Verily runs on [LeptosKit Cloud](https://leptoskit.dev/guide/41-leptoskit-cloud.html)
as the project `verily`. Merging to `main` deploys it. The `[cloud]` table in
[`leptoskit.toml`](../leptoskit.toml) sets the size, replicas and database;
the cloud holds the secrets.

## What a merge does

1. A push to `main` runs the [`ci`](../.github/workflows/ci.yml) workflow.
2. When every job passes, [`deploy`](../.github/workflows/deploy.yml) checks
   out the tip of `main` and runs `lk cloud deploy --environment production`.
   It deploys nothing when that commit's own checks haven't passed yet, because
   it runs again once they do.
3. The cloud builds the [`Dockerfile`](../Dockerfile), starts the new version
   beside the old one, and moves traffic once `/readyz` answers. The new
   version applies any database migrations as it starts.

A deployment that fails to build or start leaves the version before it
serving, and the workflow run turns red. To deploy the tip of `main` again by
hand, run the `deploy` workflow from the repository's Actions tab. It refuses
a commit whose checks haven't passed.

Two versions share the database for a short time in every rollout, so a
migration must keep the version before it working. Remove a column or table
one deployment after the code stops using it.

## Set up once

Do these from a machine signed in with `lk cloud login`, in this repository.

### The project

```sh
lk cloud project create verily
lk cloud env create staging
```

The database needs PostGIS 3, which an environment's own database role isn't
allowed to create. The cluster needs two things for it:

- A Postgres image with PostGIS, which `[postgres].image` in its platform
  configuration sets.
- A LeptosKit Cloud with
  [leptoskit#1621](https://github.com/leptoskit/leptoskit/pull/1621), which puts
  the schema `extensions` on every database's search path. An older one clears a
  database's settings at each deployment, so a search path set by hand is gone
  before the migrations run.

From the LeptosKit release after 0.5.1, `lk cloud deploy` also tells the cloud
which extensions the migrations create, and the cloud creates them before the
app starts. With 0.5.1, the cluster's operator does that once in each
environment's database, after its first deployment has made the database and
stopped at the migration. The next deployment then goes through:

```sql
CREATE SCHEMA extensions;
GRANT USAGE ON SCHEMA extensions TO PUBLIC;
CREATE EXTENSION postgis SCHEMA extensions;
```

Don't use the schema `public`. The app's role can write there, and the script
of a later extension would run as the administrator beside whatever it had put
there.

### The deploy token

```sh
lk cloud token create github-verily-deploy --scope deploy
```

The token belongs to this project alone and can only deploy it. Save it as the
secret `LEPTOSKIT_CLOUD_TOKEN` of the GitHub environment `production`, and let
only the `main` branch use that environment. A token expires after 90 days
unless `--expires` says otherwise. The workflow run fails when it has expired,
and the live version keeps running.

### Secrets

Set each one with `lk cloud secret set <NAME>`, which reads the value from
standard input. `--environment staging` sets it for staging. A change applies
at the next deployment. Never reuse a development value, and use different
values in staging and production.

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
`lk cloud var set VERILY_AUTH_EMAIL_FROM "Verily <hello@example.com>"`.

`monosecret.toml` declares the optional ones, for AI verification, device
attestation and rewards.

**Leave rewards off for now.** Without `VERILY_REWARD_ESCROW_MODE` they are off.
The server checks a funding payment only once, right after it is signed, and
accepts only a finalized escrow. Real funding would often show as failed while
the money is locked, and a second try could lose track of the first escrow.

These commands make the generated values. They never print one:

```sh
base64url() { openssl rand -base64 32 | tr '+/' '-_' | tr -d '=\n'; }

printf '%s:%s' "$(date +%Y-%m)" "$(base64url)" | lk cloud secret set AUTH_ENCRYPTION_KEYS
base64url | lk cloud secret set VERILY_RECEIPT_SIGNING_PRIVATE_KEY
openssl rand -base64 32 | tr -d '\n' | lk cloud secret set VERILY_ABUSE_RISK_SALT
openssl rand -base64 32 | tr -d '\n' | lk cloud secret set VERILY_WEBHOOK_SIGNING_MASTER_KEY
```

### Settings the cloud provides

The cloud sets `DATABASE_URL`, `PORT` and its own `LEPTOSKIT_` names, and
refuses an attempt to set them. `verily_backend::Hosting` reads them:

| Name                           | What Verily uses it for                                                               |
| ------------------------------ | ------------------------------------------------------------------------------------- |
| `LEPTOSKIT_DEPLOYMENT`         | Knowing that the cloud started the process                                            |
| `LEPTOSKIT_PUBLIC_ORIGIN`      | The origin for sign-in, OAuth and MCP, unless `VERILY_AUTH_ORIGIN` is set             |
| `LEPTOSKIT_DB_MAX_CONNECTIONS` | The size of the database pool                                                         |
| `cf-connecting-ip` (header)    | Each client's address for rate limits, unless `[auth].client_ip_header` names another |

## Use a domain

```sh
lk cloud domain add app.verily.fun
lk cloud domain verify app.verily.fun
```

The first command prints the DNS records to publish. The first verified domain
becomes the public origin at the next deployment. Passkeys belong to the
domain they were made on, so attach the domain before people sign up. Then add
its Google redirect URL, and build the phone apps with it as
`VERILY_API_ORIGIN`.

## Look after it

| To                          | Run                                     |
| --------------------------- | --------------------------------------- |
| See whether it is ready     | `lk cloud status`                       |
| Read its logs               | `lk cloud logs --follow`                |
| List deployments            | `lk cloud deployments`                  |
| Return to an earlier one    | `lk cloud rollback <number>`            |
| Back up the database        | `lk cloud db backup`                    |
| Try a change before merging | `lk cloud deploy --environment staging` |
| See the cost of a change    | `lk cloud estimate`                     |

A rollback reuses the earlier image and leaves the database as it is. The next
merge to `main` deploys on top of it, so revert the commit as well.

The cloud schedules no backup of a shared database. Take one before a risky
migration. `lk cloud db restore` brings PostGIS back as well, once the cloud
runs the version that creates extensions itself.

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
