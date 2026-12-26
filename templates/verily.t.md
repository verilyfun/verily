<!-- {@verilyStack} -->

| Piece        | Choice                                                                                                                                |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------- |
| App & Web    | [LeptosKit](https://github.com/leptoskit/leptoskit) (`verily_app/`), `leptoskit_skribble`, bundle `{{ leptoskit.native.package_id }}`                    |
| Server       | LeptosKit Axum + RPC + Auth + Jobs (`verily_backend/`), PostgreSQL 19 + PostGIS 3.7 (port `{{ leptoskit.serve.port }}`)                                     |
| MediaPipe    | [`leptoskit/mediapipe`](https://github.com/leptoskit/mediapipe) (on-device HUD + server replay)                                       |
| Evidence     | Private Backblaze B2 (S3v4), version-pinned, short retention                                                                          |
| Verification | Rules + Key Attestation / App Attest / Play Integrity + OpenRouter council + manual review                                            |
| Rewards      | `verily_escrow` ([Pina](https://github.com/pina-rs/pina)) + [`pina-rs/solana_kit`](https://github.com/pina-rs/solana_kit) + Cloud KMS |
| Toolchain    | devenv (Nix), Rust, Monosecret, mdt, Docker                                                                                           |

<!-- {/verilyStack} -->

<!-- {@verilyLayout} -->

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
| `android/`, `ios/`, `macos/`, `linux/`, `windows/`, `web/` | LeptosKit native and web hosts for `{{ leptoskit.native.package_id }}`                                  |
| `programs/verily_escrow/`                                  | Isolated Pina reward escrow workspace (`_sbf` is its deploy-only cdylib)             |
| `brand/`                                                   | Exported logo and icon files                                                         |
| `docs/`, `templates/`                                      | Architecture docs and `mdt`-managed reusable documentation templates                 |

<!-- {/verilyLayout} -->

<!-- {@verilyLocalPorts} -->

Run everything through `devenv shell` from the repository root so local work
uses the pinned Rust, Pina, Agave, mdt, and Monosecret toolchains. Verily's
local ports avoid conflicts with other projects: landing page `8183`, LeptosKit
server `{{ leptoskit.serve.port }}`, Postgres `8191`. Development needs no
cloud secrets: evidence is stored locally, media proof goes to manual review,
and reward escrow stays disabled or simulated until configured.

<!-- {/verilyLocalPorts} -->

<!-- {@verilyCheckLanes} -->

| Lane                | What it checks                                                                                                                                          |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `lint:all`          | `dprint`, `nixfmt`, `cargo fmt`, `docs:check` (`mdt check` + doc tests), `cargo audit`, Clippy, Pina lint + migrations, `ktlint`/`swiftlint`, `lk lint` |
| `test:kit`          | `cargo check --bin verily-kit`, every root workspace crate suite, doc tests, and Rust doctests                                                          |
| `test:escrow`       | `verily_escrow` unit + doctest suites, SBF build, Pina IDL refresh, and Mollusk SPL Token suite                                                         |
| `docs:check`        | Opt-in (also run by `lint:all`): `mdt check` against `templates/` plus `cargo test --test docs --locked`                                                |
| `test:postgres`     | Opt-in: runs the backend and rewards tests that `cargo test` skips against PostGIS 3.7 on PostgreSQL 19 (start it with `devenv up`)                     |
| `test:server-image` | Opt-in: builds `Dockerfile` (`linux/amd64`), boots it against PostGIS 3.7 on PostgreSQL 19, checks `/healthz`, `/readyz`                                |

<!-- {/verilyCheckLanes} -->

<!-- {@verilyBrandVerification} -->

Run `devenv shell site:build` to regenerate `dist/site` using the canonical
brand geometry and tokens from `verily_ink`, and
`cargo test -p verily_ink -p verily_site --locked` from the repository root to
verify the mark, wordmark, and colour-token invariants.

<!-- {/verilyBrandVerification} -->
