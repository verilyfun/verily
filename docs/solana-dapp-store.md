# Solana dApp Store releases

[`solana-dapp-store.yml`](../.github/workflows/solana-dapp-store.yml) submits a
new APK to the Solana dApp Store after the first listing exists. It is
**disabled** until [`listing.json`](../tool/store/solana/listing.json) on `main`
has `"enabled": true`. The first listing is made by hand.

## What a release does

The workflow follows the same two signals as the Play AAB signing: the tag's
`release` run, or a published stable release. Trusted `main` compares the release
commit with `shipped_sha`, the commit of the APK people have from the store.

| Changed since `shipped_sha`                               | Result                                                   |
| --------------------------------------------------------- | -------------------------------------------------------- |
| The Android library, host, a native plugin or a build pin | Build, sign, verify and submit a new APK, once declared  |
| Only screens, translations and shared guest code          | Nothing is submitted. A warning says it wasn't delivered |
| Only server, web, iOS, desktop, docs, tests or tooling    | Nothing is submitted                                     |
| Anything the classifier can't place, even beside a change | The run fails. Nothing is submitted until handled        |

A [graduated release](deploying.md#graduate-a-commit-to-production) is a commit
of its own that never lands on `main`. The copy on `main` of
[`tool/release_source.sh`](../tool/release_source.sh) names the commit of `main`
whose code it ships, and refuses it when anything but the version, the build
number, the notes and monochange's release record differs. The history that must
declare a change, the signing check and the order of two releases go by that
commit. The APK is built from the release commit, and `shipped_sha` names that one
too.

**CodePush never reaches dApp Store users.** LeptosKit's strict CodePush tracks
accept only `internal` and `direct` distribution and exclude every store, so
even once `[codepush]` is configured a dApp Store install gets no interface
update. An interface-only release is skipped with a warning that its changes
have not reached dApp Store users; they arrive with the next native release.

## How changes are placed

[`route.sh`](../tool/store/solana/route.sh) reads both commits as git data.
[taplo](https://taplo.tamasfe.dev) 0.10.0 turns their manifests, lockfile and
`leptoskit.toml` into JSON, and the rules in
[`route.jq`](../tool/store/solana/route.jq) place each path, with Cargo's
answer for a dependency change ([Asking Cargo](#asking-cargo)). No repository
code runs, and malformed TOML fails the run.
[`install-taplo.sh`](../tool/store/solana/install-taplo.sh) installs the pinned
release after checking its SHA-256; `route.sh` refuses any other version.

- **Crates the Android library links** are the dependency closure of
  `verily_kit_android` in `Cargo.lock`, across every feature and target, so it
  errs towards native. A file in such a crate is native, except its `tests/`,
  `benches/`, `examples/`, `apple/`, `apple-tests/`, `Package.swift` and
  top-level Markdown.
- **What the APK builds** decides lockfile and workspace pin changes. A lockfile
  can't say which of its packages a target or feature leaves out, so a change
  inside that closure asks Cargo, at both commits, what it builds the library
  from: `cargo tree --locked --target aarch64-linux-android --package
  verily_kit_android --edges normal,build`. Build scripts, proc-macros and their
  dependencies count, built for the host that runs it; CI runs it on the same
  x86-64 Ubuntu runners as the APK build. An Apple-only or server-only package
  is not what the APK builds.
- **`Cargo.lock`** is native when a package Cargo builds for the APK changed
  version, source, checksum or dependencies among those packages. Otherwise it
  is interface-only when `verily_app`'s lockfile closure changed, and unrelated
  otherwise. Workspace package versions are ignored: a release bump is
  metadata.
- **`Cargo.toml`** ignores versions. A `[workspace.dependencies]` entry is native
  when Cargo builds the package it names for the APK, interface-only when
  `verily_app`'s closure holds it, and unrelated otherwise. Profiles, patches,
  the resolver and inherited package settings other than descriptive metadata
  are native. A member manifest that changed only its version is unrelated;
  otherwise it is its crate's.
- **`leptoskit.toml`** ignores `[app].version`. `[app]`, `[native]`,
  `[codepush]`, `[theme]` and `[build]` are native, `[l10n]` and `[plugins]` are
  interface, the server's tables are unrelated, and any other table is unknown.
- **Build pins** are native even though their files are tooling: the `LEPTOSKIT_`,
  `ANDROID_` (SDK platform, build-tools, NDK, CMake and the SDK package list),
  `GRADLE_`, `BUNDLETOOL_`, `NDK_`, `JAVA_`, `RUST_` and `CARGO_` assignments in
  `tool/store/android/install-tools.sh`, and the `build-apk` job's runner, Rust
  toolchain, targets and build environment in `solana-dapp-store.yml`.
  `BINARYEN_` (wasm-opt) is interface. Other edits to those files, other jobs,
  the secret tools' pins and the Play release's own pins are unrelated.
- **Other paths:** `rust-toolchain.toml`, `.cargo/`, `android/`, the launcher
  icon sources (`brand/verily-app-icon*`) and `assets/fonts/` are native.
  Screens, shared guest crates and `assets/app.css` are interface. The server,
  other platforms, docs, tests, CI and release tooling under `tool/` are
  unrelated. A workspace crate the library doesn't link is interface when
  `verily_app` depends on it, and unrelated otherwise. Anything else is unknown.

Run it locally with
`bash tool/store/solana/route.sh classify --base <shipped> --head <release>`.

### Asking Cargo

`route.sh` asks Cargo only when one of those changes needs it, and never runs
the commit. Cargo reads a copy of the commit's tree in a new temporary
directory: the manifests and lockfile are real, every other file is empty, and
no `.cargo/` or `rust-toolchain` file is copied. It runs under `env -i` with only
`PATH`, rustup's toolchains, TLS certificates and the proxy, an empty `HOME` and
a fresh `CARGO_HOME`. No token, credential or Cargo setting from the runner or
the repository reaches it. `cargo tree` runs no build script or proc-macro. It
downloads locked crates from crates.io and checks them against the lockfile's
checksums.

Before Cargo starts, a commit whose lockfile locks a package from anywhere but
crates.io or the repository fails the run. So does a manifest that names a git
repository, another registry, a `[patch]` for another source, or a workspace
root elsewhere. Cargo would fetch those before it checks the lockfile, and their
URLs come from the change being placed. Git also may not use any protocol. A
missing `cargo`, a lockfile Cargo rejects, a failed download, or output that
isn't a package from crates.io or the copy fail the run too. Nothing falls back
to a guess.

## Unknown changes

A pull request with a path `route.jq` can't place fails the
`Verify release version and build counter drift` check. The base commit's rules
decide, so a rule added in that pull request doesn't help it. Add the rule in a
pull request of its own, merge it, and take `main` into the first one. A release
that still meets such a path publishes nothing until `route.jq` on `main` places
it; then re-run the release.

## Declaring native changes

A native change says so in the pull request that makes it, by **adding** a
changeset that gives `verily_kit`, the root Cargo package whose version is the
app's, a major bump:

```md
---
verily_kit: major
---

# Say what needs the new app
```

The file sits directly under `.changeset/`. Its frontmatter opens on the first
line and closes with `---`, and a summary follows. Each frontmatter line is
`package: bump` or a package followed by indented `bump`, `type` or `version`
lines. The format is monochange's, which the development shell pins. Editing a
changeset that is already on `main`, or copying one, doesn't count.

The same rule holds three times, each read by trusted code:

1. **The pull request.** `Verify release version and build counter drift` runs
   the base commit's `route.sh`, not the pull request's, on the change from the
   merge base. Only the pull request that adds the router meets a base without
   one and uses its own.
2. **The plan.** Every commit on `main` since the code of `shipped_sha` that
   changes the app must add its own breaking changeset, read from that commit. A
   changeset in another commit doesn't declare it, and the release may have
   consumed it since. The release's version must then break compatibility with
   the shipped one under Cargo's SemVer rule, which this repository's versions
   follow: the major version from 1.0.0, the minor before it (0.1.0 to 0.2.0),
   the patch before 0.1.0. A release that kept compatibility didn't release the
   break.
3. **The submission.** The submit job asks again just before it submits.

## Signing and submission

1. `solana-dapp-apk` environment: builds the release commit with the dApp Store
   keystore, then checks package, version, version code, that it isn't
   debuggable, its size and that the only signer is `certificate_sha256`.
   Package and version are compared as text. The size limit is 256 MiB
   (268,435,456 bytes, inclusive): the most the pinned publisher CLI reads from
   a local `--apk-file`. It is that tool's limit, not a promise that the dApp
   Store portal or its review accepts an APK that large.
2. `solana-dapp-store` environment: downloads that APK and checks its SHA-256,
   size and signature again. Trusted `main`'s router then authorizes the
   submission: the listing's `package`, `shipped_sha`, `certificate_sha256`,
   `app_mint` and `publisher` must still be what the plan used, the release
   must still be a declared native one at the planned version and build, its
   release must still be published, and the ledger must allow it. The publisher
   keypair's public key must be `publisher`.
3. It runs `solana-kit-publisher` 0.1.5 from merged
   `pina-rs/solana_kit@d96d82f28a328bc8f2689a87f8bd0a57297608d6` with all seven
   `--expect-release` fields and the idempotency key `verily-<build>-<commit>`,
   in a directory that must not hold earlier publisher state. The portal API key
   reaches it on stdin and the keypair as a private file, so neither is in its
   environment. The release notes read `verily <version>`.
4. A submission counts only when the publisher exits cleanly and wrote both
   `.solana-kit-publisher/strict.json` and `checkpoint.json` for it: the strict
   record holds exactly the expected release, release and session IDs, the
   release mint, no pending signature, `minimum_stage` `Submitted` and
   `submitted: true`; the checkpoint has the same IDs and idempotency key, no
   pending effect and isn't deleted. Anything else fails the step.

Secrets come only from MonoSecret using
[`monosecret.toml`](../tool/store/solana/monosecret.toml), one standalone
profile per environment. `dapp_apk` reads verily's own signing key from the
`verily` vault. `dapp_publish` reads the shared publisher wallet and portal key
from the dedicated `solana-dapp-publisher` vault; they are never copied into the
`verily` vault.

Build output is suppressed. Publisher output comes from the portal, so it is
never printed. The run's checkpoint artifact keeps the session, mint and
signature identifiers needed to reconcile a submission.

## Never submitting twice

The workflow's run history is the ledger. Any `Submit to Solana dApp Store` step
that started counts, whether or not it finished, in an earlier run or an earlier
attempt of the same run. A step that hasn't started (pending, queued or no
status, and no start time) doesn't count, so the check never blocks its own run.
Before allowing a build and again just before submission, the workflow checks
that GitHub lists the active run with the runner's run ID, number and attempt,
and the release commit in its run name. The run number must be at least
`ledger_from_run`. An empty or stale list can look complete without this check.
Manual dry runs never authorize a build or submission.

- A success always stops another submission. The same commit is skipped. Any
  other commit not at or behind `shipped_sha` fails the release.
- An attempt that started and didn't succeed may have reached the store, so it
  fails every later release and is **never retried on its own**.
- Gaps from `ledger_from_run` onward, incomplete run or job lists, and a
  successful submit job without its submit step all block publication.
  A run's `startup_failure` can explain missing jobs only for its latest
  attempt. Every earlier attempt must still list its jobs.

After each submission, once the store has approved it, open a pull request
setting `shipped_sha` to that commit. Do this before the next native release.

If an attempt failed, check the publisher portal and the recorded signature
first. If something reached the store, finish it with
`solana-kit-publisher resume --expect-release release.json` from a directory
holding the run's checkpoint artifact (both files under
`.solana-kit-publisher/`, plus `release.json`), then record it as shipped. Only
if nothing was submitted, reconcile exactly that attempt in `listing.json`:

```json
"reconciled": [{ "sha": "<commit>", "run_id": 1234567890, "run_attempt": 1 }]
```

and re-run the release. An entry excuses that one failed attempt, never the
commit: a later failure blocks again, and an entry that names a success or no
attempt in the history fails the release. Entries for commits at or behind
`shipped_sha` no longer matter and can be removed.

Don't delete this workflow's runs. If GitHub has expired runs that no longer
matter, raise `ledger_from_run` to the first run number that must still exist,
in the same reviewed pull request that moves `shipped_sha` past every
submission before it.

## Before enabling

None of this exists yet.

1. Generate a dApp Store signing key. It must not be the Google Play upload or
   app signing key. Keep an offline backup: every update must use it.
2. In the `verily` 1Password vault, add `android-dapp-apk` (`KEYSTORE_BASE64`,
   `KEYSTORE_PASSWORD`, `KEY_ALIAS`, `KEY_PASSWORD`). Keep the publisher wallet
   and portal key in the dedicated `solana-dapp-publisher` vault as item
   `publisher` (`API_KEY`, `KEYPAIR`).
3. Create the `solana-dapp-apk` and `solana-dapp-store` GitHub environments,
   restricted to `main` with required reviewers. Give each its own
   `OP_SERVICE_ACCOUNT_TOKEN`: `solana-dapp-apk`'s reads only
   `verily/android-dapp-apk`, and `solana-dapp-store`'s reads only the
   `solana-dapp-publisher` vault. GitHub creates a missing environment
   unprotected, so do this before enabling.
4. Sign the first APK by hand with that key, publish the first listing in the
   publisher portal, and fund the publisher wallet with SOL.
5. Set `shipped_sha` (the listed APK's commit), `certificate_sha256` (lowercase
   hex, no colons), `app_mint`, `publisher` and `enabled` in `listing.json`.
   `package` stays `fun.verily.app`.
6. Make sure `Verify release version and build counter drift` is a required
   check; the pull request gate runs inside it.
