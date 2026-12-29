# Verily

**Do it. Prove it. Get paid.** [verily.fun](https://verily.fun)

Verily is an actions database where every action happens somewhere real.

- **Creators post actions** with a place (a pin and a radius, or a code that
  only exists at the venue), the proof they need (video, photo, audio, a motion
  pattern, or reps counted by the camera), and an optional reward.
- **Participants do them** with proof captured live in the app. There is no
  upload button: the camera is the only way in, each attempt gets a fresh
  spoken challenge, and every capture is signed on the device.
- **Verily verifies the proof** with deterministic rules (place, venue codes,
  motion traces), device integrity (Android Key Attestation, Play Integrity,
  Apple App Attest / DeviceCheck), MediaPipe local-check replay, an OpenRouter
  AI verifier or council behind `ModelInputSecurity`, and people for the hard
  cases. Every rejection can be appealed once.
- **Rewards are escrowed** on Solana before the action goes live, and pay out
  one fixed amount per verified completion.

See [`PRODUCT.md`](PRODUCT.md) for the product, [`DESIGN.md`](DESIGN.md) for
the design system (built with `leptoskit_skribble` and `verily_ink`), and
[`docs/`](docs) for how verification, evidence storage, escrow, provenance, and
the LeptosKit architecture work.

To post an action that pays people, follow
[Create a rewarded action](docs/create-a-rewarded-action.md). It covers the app,
the API, and agents.

## Stack

<!-- {=verilyStack} -->

| Piece        | Choice                                                                                                                                |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------- |
| App & Web    | [LeptosKit](https://github.com/leptoskit/leptoskit) (`verily_app/`), `leptoskit_skribble`, bundle `fun.verily.app`                    |
| Server       | LeptosKit Axum + RPC + Auth + Jobs (`verily_backend/`), PostgreSQL 19 + PostGIS 3.7 (port `8184`)                                     |
| MediaPipe    | [`leptoskit/mediapipe`](https://github.com/leptoskit/mediapipe) (on-device HUD + server replay)                                       |
| Evidence     | Private Backblaze B2 (S3v4), version-pinned, short retention                                                                          |
| Verification | Rules + Key Attestation / App Attest / Play Integrity + OpenRouter council + manual review                                            |
| Rewards      | `verily_escrow` ([Pina](https://github.com/pina-rs/pina)) + [`pina-rs/solana_kit`](https://github.com/pina-rs/solana_kit) + Cloud KMS |
| Toolchain    | devenv (Nix), Rust, Monosecret, mdt, Docker                                                                                           |

<!-- {/verilyStack} -->

## Repository layout

<!-- {=verilyLayout} -->

| Path                                                       | What                                                                                 |
| ---------------------------------------------------------- | ------------------------------------------------------------------------------------ |
| `src/`, `leptoskit.toml`                                   | Top-level LeptosKit shell (`verily-kit` server binary) and workspace config          |
| `verily_app/`                                              | Shared LeptosKit screens, routes, MediaPipe movement trackers, and wallet client     |
| `verily_backend/`                                          | LeptosKit RPC operations, Postgres/PostGIS + SQLite schema, auth, partner HTTP, jobs |
| `verily_api/`                                              | Shared DTOs between `verily_app` and `verily_backend`                                |
| `verily_shared/`                                           | Canonical motion, movement, local-check, and cryptographic hashing primitives        |
| `verily_verification/`                                     | Key Attestation, App Attest, Play Integrity, MediaPipe replay, B2 S3, OpenRouter     |
| `verily_rewards/`                                          | Reward pool state machine, Cloud KMS custody, and `pina-rs/solana_kit` submission    |
| `verily_attest/`                                           | Native hardware attestation plugin (Android Keystore/Play Integrity, iOS App Attest) |
| `verily_capture/`                                          | Native live capture plugin (CameraX/AVFoundation photo, video, audio, QR, motion)    |
| `verily_ink/`                                              | Hand-drawn Skribble tokens, marks, and sketches shared by the app and landing page   |
| `verily_site/`                                             | verily.fun static landing page generator                                             |
| `android/`, `ios/`, `macos/`, `linux/`, `windows/`, `web/` | LeptosKit native and web hosts for `fun.verily.app`                                  |
| `programs/verily_escrow/`                                  | Isolated Pina reward escrow workspace (`_sbf` is its deploy-only cdylib)             |
| `brand/`                                                   | Exported logo and icon files                                                         |
| `docs/`, `templates/`                                      | Architecture docs and `mdt`-managed reusable documentation templates                 |

<!-- {/verilyLayout} -->

## Getting started

<!-- {=verilyLocalPorts} -->

Run everything through `devenv shell` from the repository root so local work
uses the pinned Rust, Pina, Agave, mdt, and Monosecret toolchains. Verily's
local ports avoid conflicts with other projects: landing page `8183`, LeptosKit
server `8184`, Postgres `8191`. Development needs no
cloud secrets: evidence is stored locally, media proof goes to manual review,
and reward escrow stays disabled or simulated until configured.

<!-- {/verilyLocalPorts} -->

Install the matching LeptosKit CLI once per checkout and again after an SDK
upgrade. The development shell selects the project-local `lk`.

```bash
devenv shell -- cli:install
devenv up -d
devenv shell dev:kit
```

To use the CLI directly, run these commands from the root in `devenv shell`.

```sh
lk doctor
lk dev
lk lint
lk db check
lk db migration create <name>
lk build
lk build --platform ios
lk build --platform android
```

Or on a connected Seeker, another Android phone, or an emulator, by its serial
from `adb devices`:

```bash
devenv shell dev:seeker
SEEKER_DEVICE_ID=emulator-5554 devenv shell dev:seeker
```

Add `VERILY_OPENROUTER_API_KEY` to the ignored `.env` (mode `0600`) to let the
action editor draft an action for you. For AI checks of proof, also add the
[settings that approve their cost](docs/openrouter-verification.md#configuration).
In a debug build, sign-in emails stay in LeptosKit's development
mailbox at `http://localhost:8184/_leptoskit/mail` (absent from release builds),
and the server seeds four live actions in central London
(`verily_backend::DEFAULT_LOCATION`) on first start.

The browser uses its own origin and session cookie. Native builds read
`VERILY_API_ORIGIN` at compile time, and a build without it says that sign-in
isn't available. `dev:seeker` sets it. For any other native build, name the
local server yourself, and start the server with the same value, because it
also decides where the app uploads proof:

- iOS Simulator, and Android over `adb reverse`: `http://127.0.0.1:8184`, which
  is the server's default.
- Android emulator without `adb reverse`: `http://10.0.2.2:8184`.

Debug Android builds may use plain HTTP for those addresses only
(`android/app/src/debug`). Release builds need an HTTPS `VERILY_API_ORIGIN` with
a matching entry in `[native.plugin-options.http].origins`.

## Connect an agent

Add `http://localhost:8184/mcp` to an MCP client in development. Sign in and
choose what the agent may do. It can browse, and prepare actions for you, but
every change waits until you confirm it on your phone. To revoke access, open
**Settings → Connected agents** and select **Disconnect** for that agent.
See [Run Verily from an agent](docs/mcp.md) for the tools, how to create a
rewarded action, and how confirmations are checked.

## Checks & documentation sync

```bash
devenv shell lint:all
devenv shell test:all
devenv shell docs:sync
devenv shell docs:check
```

<!-- {=verilyCheckLanes} -->

| Lane                | What it checks                                                                                                                                          |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `lint:all`          | `dprint`, `nixfmt`, `cargo fmt`, `docs:check` (`mdt check` + doc tests), `cargo audit`, Clippy, Pina lint + migrations, `ktlint`/`swiftlint`, `lk lint` |
| `test:kit`          | `cargo check --bin verily-kit`, every root workspace crate suite, doc tests, and Rust doctests                                                          |
| `test:escrow`       | `verily_escrow` unit + doctest suites, SBF build, Pina IDL refresh, and Mollusk SPL Token suite                                                         |
| `docs:check`        | Opt-in (also run by `lint:all`): `mdt check` against `templates/` plus `cargo test --test docs --locked`                                                |
| `test:postgres`     | Opt-in: runs the backend and rewards tests that `cargo test` skips against PostGIS 3.7 on PostgreSQL 19 (start it with `devenv up`)                     |
| `test:server-image` | Opt-in: builds `Dockerfile` (`linux/amd64`), boots it against PostGIS 3.7 on PostgreSQL 19, checks `/healthz`, `/readyz`                                |

<!-- {/verilyCheckLanes} -->

## Production container

The tip of `main` deploys to LeptosKit Cloud staging once its checks have
passed. The [graduate workflow](docs/deploying.md#graduate-a-commit-to-production)
turns a commit that staging ran into a release, and publishing that release
deploys it to production. See
[Deploying to LeptosKit Cloud](docs/deploying.md) for the release guards,
environment credentials, and prerequisites.

```bash
docker build --platform linux/amd64 -t verily-kit .
```

Set `VERILY_AUTH_ORIGIN=https://app.example.com` at runtime, replacing the
example with the public HTTPS origin clients use to reach Verily. The Compose
`server` service passes this variable through. Include a non-default port if
needed. Omit credentials, paths, trailing slashes, queries and fragments.

You can also set `auth.origin` in a mounted `/app/leptoskit.toml`. The bundled
file leaves it unset. Release startup requires a canonical origin, and any
configured origin, MCP issuer and API audience must agree. Only debug builds
default to `http://localhost:8184`.

Release builds also require `VERILY_WEBHOOK_SIGNING_MASTER_KEY`. Set it to
the base64 encoding of at least 32 random bytes. Keep the master key private
and stable across replicas and deployments. Rotate each app's webhook secret
independently without changing the master key.

## Licence

All rights reserved, Ifiok Jr.
