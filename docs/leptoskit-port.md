# Moving Verily to LeptosKit

The Rust workspace replaces the Flutter app and Serverpod backend. The browser
and native hosts share the `verily_app` Wasm guest. The workspace pins the
published LeptosKit and `solana_kit_leptoskit` crates to `0.5.2` and
[`mediapipe_core` to `0.3.0`](https://crates.io/crates/mediapipe_core/0.3.0).
The Pina escrow program stays in a separate workspace under `programs/`.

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

## What the port covers

- The app covers sign-in, discovery, action editing, attempts, review and
  appeals. The backend handles place and venue checks, partner requests,
  signed receipts, webhooks and scoped MCP access.
- Native plugins handle capture and device signatures. The server supports
  versioned evidence, MediaPipe replay, model verification and manual review.
- Local development defaults to disk storage, manual review and simulated
  rewards. Release builds require private B2 storage and keep rewards disabled
  unless explicitly configured for Solana.

## Evidence so far

- **Browser layout** — 6/6 runs passed across three widths in light and dark mode.
  Each signed in, filtered the catalogue, opened a rewarded action and went
  back. Auth, tokens and catalogue responses were synthetic. Live updates
  were inactive.
- **Sign-in and MCP OAuth** — Three Chromium flows passed using the Wasm
  guest and a local Axum server backed by SQLite. They covered email sign-in
  through the demo mailbox, PKCE, consent and denial, scope enforcement,
  token refresh and disconnect.
- **Database** — On a PostgreSQL 19/PostGIS QA copy, migrations preserved
  sessions and grants, and the catalogue suite passed 16/16 including nearby
  discovery on a freshly migrated database. Nearby order and distances came
  only from rounded cell centres, and cards, details and pins carried a cell,
  never a point. Only one of two competing attempts claimed the last reward
  slot. Separate connections respected the reward pool row lock.
  CI repeats the migration, nearby and last-slot tests on every pull request.
- **Release image** — On every pull request, CI builds the `linux/amd64` image,
  boots it on an empty PostGIS database under LeptosKit Cloud's container
  limits, and waits for `/healthz` and `/readyz`.
- **Native** — The Android APK and iOS Simulator app built successfully.
  The iOS build included ball coaching. On the earlier migration build, the
  Android emulator signed in against a local server and navigated the app.
  Physical devices remain unverified, including ball inference on iPhone.

## Open release checks

- Check session restoration, publishing, capture, submission and review
  against a real backend in the browser and on both mobile hosts.
  Exercise real email delivery and Google OAuth, including cancellation and
  return to the intended screen.
- On physical phones, verify Android Key Attestation and Play Integrity and
  [iPhone App Attest and DeviceCheck](iphone-acceptance.md). Check that
  altered evidence and replayed assertions are rejected.
- Upload real private media to B2. Confirm the stored version and digest,
  replay that version, check reviewer access and verify retention cleanup.
- Test Android Mobile Wallet Adapter on a Seeker with a real wallet. Check
  cancellation, linking, devnet funding, chain confirmation before publication
  and payout retries without double payment.
- Link a real wallet in a computer's browser and in a wallet app's own browser on
  an iPhone. Check that the page finds it, and decline once.
- Fund a reward on devnet with a real wallet in a computer's browser. Decline it
  once, and check that nothing was sent. Leave the wallet's window open once, sign
  out, approve it, and check that nobody else sees anything of it. Reload the page
  once right after the wallet has sent something, and check that it finds out without
  another signature. Then end that reward and take back what's left with the same
  wallet on an Android phone.
- On Android, leave Verily's request open in the wallet, sign out and sign in as
  somebody else. Approve it then, and check that they're still asked for a wallet.
- Open partner `/link` and `/r/:request` links on cold and running phones.
  Verify domain association, consent, denial and return to a registered callback.
- Confirm an [agent's request](mcp.md) on an iPhone and an Android phone: scan
  the code with the system camera and inside Verily, on cold and running
  phones, then confirm, decline and cancel the fingerprint or face prompt.
- Check HTTPS auth and API origins, the native HTTP allowlist, receipt signing,
  Cloud KMS custody and OpenRouter guardrails. Confirm missing configuration
  blocks the affected operations and production rejects local storage and
  simulated payouts. Keep secrets and private evidence out of the run report.
