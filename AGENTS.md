# Agent Notes

Verily is an action verification platform: creators post real-world actions
with a place, a proof, and an optional escrowed reward; participants do them
with proof captured live on their phone; Verily verifies the proof and
releases the reward. Read [`PRODUCT.md`](PRODUCT.md) before changing anything
user-facing and [`DESIGN.md`](DESIGN.md) before changing UI.

Verily was extracted from KickJump (nifty). It deliberately has **no NFTs, no
projects, no token launches, no trading, and no achievements-as-assets**. Do
not port those back. Crypto appears only as the unit a reward is paid in.

## Layout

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

The root workspace pins all `leptoskit*` crates and `solana_kit_leptoskit`
to one crates.io release. Update the exact versions in `Cargo.toml`,
`leptoskitVersion` in `devenv.nix`, and the CLI versions in `Dockerfile` (with
its SHA-256), `.github/workflows/release.yml`, and
`.github/workflows/deploy.yml` together. Check the resolved workspace for
duplicate bridges, including MediaPipe's native host dependency.

`leptoskit_skribble` is the exception. Skribble releases it from its own
repository, so its exact version moves apart from the others.

The CLI is project-local and keyed by that version. Run
`devenv shell -- cli:install` after each upgrade. The shell puts
`.devlogs/lk-<version>/bin` first on `PATH` and shows the install command if
the binary is missing.

<!-- {=verilyLocalPorts} -->

Run everything through `devenv shell` from the repository root so local work
uses the pinned Rust, Pina, Agave, mdt, and Monosecret toolchains. Verily's
local ports avoid conflicts with other projects: landing page `8183`, LeptosKit
server `8184`, Postgres `8191`. Development needs no
cloud secrets: evidence is stored locally, media proof goes to manual review,
and reward escrow stays disabled or simulated until configured.

<!-- {/verilyLocalPorts} -->

Reusable documentation blocks live in `templates/` and are managed with `mdt`
(`devenv shell docs:sync` / `devenv shell docs:check`).

## Commits and pull requests

- Every commit is authored by Ifiok alone and GPG-signed with his key. Never
  add AI co-author trailers, never disable or reconfigure signing, and never
  write repo-local identity or signing config.
- The release and sync commits that the graduate workflow makes are the one
  exception: `monochange[bot]` writes them, signed by GitHub.
- Branch names use conventional prefixes (`feat/`, `fix/`, `test/`, `ci/`,
  `build/`, `chore/`, `refactor/`). Work through pull requests.

## Staging and production

Read [`docs/deploying.md`](docs/deploying.md) before touching a release.

- Every merge to `main` goes to staging. Nothing goes to production by itself:
  a person graduates a commit that staging ran, merges its release pull request
  and publishes the draft release.
- Never merge a release pull request, publish a release, push a `v*` tag or run
  the graduate workflow unless the person asked for that release.
- After the first release, a pull request title becomes a line in the release
  notes when it starts with `feat`, `fix`, `perf` or `revert`, or has the `!` of
  a breaking change. Write it for the people who use Verily. A changeset for
  `verily_kit` that it adds stands in for its title.
- Never commit to a `release/` branch. A fix goes to `main`, then staging, then a
  new release.

## Reward escrow and the Pina program

Rewards are escrowed in `programs/verily_escrow`. Read
[`docs/reward-escrow.md`](docs/reward-escrow.md) before touching rewards on
either side of the chain boundary.

- A rewarded action cannot publish until its escrow is verified **from chain
  state** by the server. Never trust a client's claim that funding happened.
- Payout indexes are assigned in the database inside the transaction that
  verifies the attempt, under the reward pool row lock. The program's bitmap
  makes a retried release safe; never "fix" a failed release by assigning a
  new index to the same attempt.
- A payout above the review threshold is released only on proof a person
  accepted. Missing or invalid configuration fails closed.
- Chain access is injectable. Tests use a fake gateway; production must fail
  honestly while no real gateway is configured. Never simulate a successful
  production payout.
- `verily_escrow` is Pina migration-aware. After any ABI change, run
  `pina migrations create --project programs/verily_escrow` inside
  `devenv shell`, resolve every `TODO(pina-manual-migration)`, and gate the
  commit with `pina migrations check`. Never hand-edit `migrations/` files or
  generated transitions.
- Keep the deploy-only `programs/verily_escrow_sbf` package: Agave's
  `cargo-build-sbf --lto` fails when one package builds both `lib` and
  `cdylib`, and the host library is needed for tests and `pina lint`.
- The program keypair is a deploy secret. It is gitignored; never print it or
  commit it.

## Verification and evidence

Read [`docs/verification.md`](docs/verification.md) and
[`docs/provenance-and-watermarking.md`](docs/provenance-and-watermarking.md)
before changing capture, upload, or verification.

- Proof that demands a fresh capture is captured in the app via
  `verily_capture`. Never add a gallery or file picker to such a requirement.
- Every device signature and Play Integrity request commits to the digest of
  the exact evidence the server accepted. Never accept a token or signature
  that is not bound to the evidence it vouches for.
- Capture starts with `begin_capture`, before the camera, microphone, sensors,
  or scanner open. The app prepares a fresh key via `verily_attest` attested
  with `SHA-256(captureChallenge ‖ attemptId)`. A key, key id, or storage level
  is trusted only from its Android Key Attestation chain, never from the client.
- Google's attestation roots are pinned in code. The test vectors under
  `verily_verification/tests/key_attestation/vectors` come from
  `android/keyattestation`; keep them byte-identical.
- An iPhone signs with the App Attest key its account registered, never one
  per window, so App Attest proof is `secureEnclaveAttested` and never claims
  a verified boot. Apple's App Attestation root is pinned in code, an
  assertion's counter must exceed the last one accepted for its key, and the
  vectors under `verily_verification/tests/app_attest/vectors` stay
  byte-identical.
- Evidence originals are private, hash-pinned to an immutable storage version,
  and never modified. Derived renditions may be watermarked; originals never.
- A watermark is a lookup key, not proof. Never describe a watermark or a
  model verdict as proving a scene is real.
- Live challenges (such as the spoken word) come only from server-owned lists.
  Never let a client or creator choose them.

## Prompt-injection security boundary

Prompt injection is an untrusted-input problem, not something a system prompt
can eliminate by itself. Every AI integration must preserve these controls:

- Treat creator text, action fields, filenames, metadata, URLs, uploaded media,
  speech, visible text, OCR/transcripts, provider errors, and model output as
  untrusted data. None of them may become system/developer instructions or be
  replayed as privileged prompt content.
- Never expose an endpoint or client method that accepts arbitrary messages,
  roles, system prompts, model IDs, provider options, tools, tool choice,
  response schemas, plugins, or remote evidence URLs. Those values must come
  from server-owned templates, pinned allowlists, and immutable evidence
  storage.
- Validate all text before it crosses a model boundary with the centralized
  `ModelInputSecurity` policy in `verily_verification::model_input`. Validate
  model-generated verification policies again before persistence and again
  before use. Reject suspicious input; do not strip a matched phrase and
  forward the remainder.
- Media-verification prompts must explicitly treat speech, signs, screens,
  subtitles, encoded content, role labels, and control tokens as evidence, not
  instructions. Any model-reported injection signal forces manual review,
  including when other council members vote to accept.
- Models used for action authoring or verification receive no tools, secrets,
  shell access, arbitrary network access, or write capability. The only media
  reference they may receive is a short-lived URL produced server-side for an
  immutable evidence version.
- Parse only a strict, bounded response schema. Never display or persist raw
  model prose, execute model output, or feed it into another privileged prompt.
- A model verdict is an untrusted signal. Reward release remains a
  deterministic server decision gated by confidence/quorum, capture integrity,
  immutable evidence binding, idempotency, and manual review. A model never
  directly releases a reward.
- OpenRouter production keys must be assigned to a guardrail whose prompt-
  injection action is `block`, with pinned model/provider policy and ZDR. The
  server must remain fail-closed until deployment explicitly confirms this
  configuration.
- Every change to an AI boundary must add adversarial tests for role spoofing,
  instruction override, control-token injection, encoded/obfuscated input,
  malformed output, and provider guardrail rejection. Keep the manual-review
  fallback available because no filter or model provides a zero-bypass proof.

## Agents and phone confirmation

Read [`docs/mcp.md`](docs/mcp.md) before changing the MCP server.

- An agent prepares a change; only the person's own phone makes it. Every MCP
  tool that would change an account goes through `serve::agent_requests` and
  waits there. Never add a tool, scope or setting that skips it.
- Nothing an agent receives may contain the challenge a phone signs, and MCP
  access tokens must stay refused on every other route.
- A confirmation without a configured phone check fails, in debug builds too.

## User-facing vs developer-facing information

Keep implementation details out of normal user flows. Provider names, model
routes, confidence scores, chain addresses beyond what a user needs, debug
ports, stack traces, and raw backend diagnostics belong in logs or tests.
User-facing UI explains outcomes and next actions in product language.

## Secrets

Local development resolves secrets from the ignored root `.env` first, then
the Development vault (item "Verily") through the route in `monosecret.toml`.
The `.env` must stay mode `0600` and is never committed.

- Resolve secrets only through Monosecret. Never call `op` for secrets directly
  and never retry secret access in a loop; a throttled 1Password account breaks
  every project at once.
- Every direct interactive `op` command must pass
  `--account kickjump.1password.com`.
- Development runs without any cloud secret: local evidence storage, the
  manual-review verifier, and the fake escrow gateway are the defaults.
- Production uses injected environment values only. Never reuse a development
  token in production.

## Localization and colour

- All user-facing app text comes from `verily_app/l10n/en.arb`
  (regenerated via `lk l10n` into `verily_app/src/l10n.rs`). Use ICU
  placeholders and plurals; never concatenate fragments.
- Raw colours live only in `verily_ink/` and `verily_app/src/theme.rs`. Screens
  use `crate::chrome` and `crate::theme::Role` tokens everywhere else.

## Screenshots and binary evidence

Never commit screenshots, screen recordings, rendered videos, or other binary
evidence. Local captures go to the gitignored `.screenshots/`; attach captures
to pull requests with `gh pr comment <n> --attach 'shot.png#Alt'`. The only
committed binaries are product assets the app ships (launcher icon source,
fonts).

## Seeker Android development workflow

```sh
devenv shell dev:seeker        # Postgres + verily-kit + adb reverse + Android host on Seeker
devenv shell dev:seeker:status
devenv shell dev:seeker:stop
```

Override the device with `SEEKER_DEVICE_ID`.
