# Action verification

This is how the Verily server turns proof into a verified completion. It covers
actions, requirements, attempts, verifiers, review, and how the pieces lock
together. Evidence bytes are covered in [evidence storage](evidence-storage.md),
model verification in [OpenRouter verification](openrouter-verification.md) and
the [cloud verifier contract](video-verifier-contract.md), escrowed rewards in
[reward escrow](reward-escrow.md), third-party Apps in [platform](platform.md),
and the RPC surface in [`verily_app::ops`](../verily_app/src/ops.rs).

## Actions are creator-owned

Any signed-in account can create an action. There are no projects: a row in
`actions` belongs to its `creator_id`, and `(creator_id, action_key)` is
unique. Two creators can use the same key; one creator cannot reuse theirs.

- **Revisions.** Only a draft can be edited, so every attempt is judged by the
  rules it accepted. Each change raises `revision`. The app's `save_action`
  reads the current revision itself, so when two editors have the same draft
  open, the last save wins.
- **Status.** `draft`, then `active` once it is published, then `paused` or
  `completed`. `private` marks the hidden action behind an App's
  [verification request](platform.md).
- **Schedule.** `recurrence` is `once` or `daily`; daily periods are computed in
  the action's IANA `time_zone`. `opens_at`, `closes_at`, and
  `max_verified_completions` bound when and how often it can be completed.
- **Public creator name.** Participants see `creator_display_name`, the name on
  the creator's profile, never an email or account id.
- **Templates.** `list_templates` returns twelve starting points
  (`visit-a-place`, `ten-squats`, `ten-push-ups`, `event-check-in`,
  `clean-up-a-park`, `spoken-pledge`, `football-kick-ups`, `phone-spin`,
  `still-minute`, `coffee-shop-stamp`, `app-milestone`, `morning-run-check`).
  They never carry a venue code, an App, or a reward.
- **AI drafting.** `draft_action_from_prompt` turns a plain idea into a draft
  proposal through OpenRouter. Without `VERILY_OPENROUTER_API_KEY` the editor
  says that drafting isn't available; templates always work. See
  [OpenRouter verification](openrouter-verification.md).

## Requirements

An action has one to five proofs, at most one of each kind. Their rules are
stored as JSON in `actions.requirements_json`:

| Kind (`ActionRequirementKind`) | Checked by                                                          |
| ------------------------------ | ------------------------------------------------------------------- |
| `video`, `photo`, `audio`      | Upload pipeline, then a media verifier or a person                  |
| `location`                     | Radius, accuracy, freshness, and travel plausibility                |
| `qrCode`                       | Server-issued, single-use, short-lived codes (`vqr_` prefix)        |
| `motion`                       | The phone's sensor trace, recomputed on the server                  |
| `externalApp`                  | The creator's Verily App: it pushes a confirmation, or Verily pulls |

`externalApp` is the `external` kind in [platform](platform.md). Its rule has an
`appVerificationMode`: `push` (the App calls `POST /api/v1/confirmations`) or
`pull` (the participant taps "I did it" with `request_app_verification` and
Verily calls the App's webhook; see
[platform](platform.md#verification-push-or-pull)).

Checks for signed proofs from other sources (Reclaim claims and DKIM email
receipts) exist but no requirement uses them. See
[third-party proofs](third-party-proofs.md).

A media requirement may also carry a `localCheck` (gesture, object, or sound),
replayed on the server; see [below](#local-checks-replayed-on-the-server).

The three media kinds share one set of rules: a verification prompt, duration
bounds (none for photos; 3 to 300 seconds for recordings), a minimum
confidence, `verificationPolicy` (`singleModel` or `modelCouncil`), an optional
movement with its repetitions, and `spokenChallengeRequired`.

[`catalogue/proof_rules.rs`](../verily_backend/src/serve/catalogue/proof_rules.rs)
checks every rule before it is stored. Creator text that reaches a model
(titles, instructions, verification prompts) passes the central
`ModelInputSecurity` policy then, and again before use.

### No mixing

An action is either third-party or phone-verified, never both. An `externalApp`
requirement must be the only kind on its action, and its App must be one of the
creator's own Apps that is in use. The server checks this when the action is
saved, and again when it is published or resumed.

### Adding a kind or verifier

Kinds and verifiers are deliberately open-ended:

1. Add the value to `ActionRequirementKind` in
   [`records.rs`](../verily_shared/src/records.rs). The compiler then lists each
   exhaustive `match` that must decide what the kind means.
2. Decide whether it is media (`is_media` in `serve/attempts.rs`) or
   deterministic, with a submission of its own.
3. Record decisions with a new `verifier_type` string. It is bounded text, so a
   new verifier (for example `mediapipe-local-check`, below) needs no schema
   change. Store what a model answered in `evidence_verification_votes`, which
   keeps its name and exact version.

## Attempts

`begin_attempt` opens one attempt per account and period (`period_key` is `once`
or the local date for daily actions). Beginning again in the same period returns
the same attempt.

```mermaid
stateDiagram-v2
  [*] --> collectingEvidence
  collectingEvidence --> verifying: every proof sent, a recording is being checked
  collectingEvidence --> verified: every required proof accepted
  verifying --> verified: worker accepted the last proof
  verifying --> pendingReview: verifier routed to a person
  verifying --> rejected: worker rejected a proof
  collectingEvidence --> pendingReview: safety or value review
  pendingReview --> verified: reviewer accepted
  pendingReview --> rejected: reviewer rejected
  collectingEvidence --> rejected
  collectingEvidence --> capacityReached: action full
```

- **Deterministic proof** is decided in the request that sends it:
  `submit_location_proof`, `submit_qr_proof`, or `submit_motion_proof`.
- **Media proof** goes through `request_media_upload`, the upload itself, and
  `submit_media_proof`, which queues a durable check in the same transaction as
  the evidence.
- **Completion.** `complete_attempt` runs once every required proof is sent.
  When each has an accepted latest decision, it ranks the completion, enforces
  capacity, and reserves any payout. When a recording still waits for a model
  or a local check, the attempt becomes `verifying` and the check starts at
  once. It doesn't start earlier, because the phone signs a recording only
  after it is stored. Without a model or a local check only a person can
  answer, so the attempt goes straight to `pendingReview`.
- **The check.** The worker checks two recordings at a time, on a queue of
  their own that keeps at most 16 in line, and settles the attempt in the same
  transaction as its decision. The app asks for the answer every three seconds
  while the person waits on the result, and the attempt finishes without them
  too.
- **Recovery.** Every five minutes a sweep retries checks that failed or whose
  server stopped, up to three tries, and checks recordings whose sender never
  completed the attempt. After the last try, or once a safety hold is lifted,
  it hands a `verifying` attempt to a person. The proof is never lost.

### Capture integrity

Proof the phone vouches for is captured inside a **capture window** the server
opens before the camera, microphone, sensors, or scanner start. This is Phase 1
of [provenance and watermarking](provenance-and-watermarking.md#7-phased-plan)
on Android; iPhones sign with App Attest from Phase 2 (see
[Apple App Attest](#apple-app-attest)).

```mermaid
sequenceDiagram
  participant App
  participant Keystore as Android Keystore
  participant Server
  App->>Server: beginCapture(attemptId, requirementId)
  Server-->>App: captureChallenge (32 bytes), expiresAt; records T0
  App->>Keystore: fresh P-256 key, attestation challenge SHA-256(captureChallenge ‖ attemptId)
  Note over App: capture (camera warms up while the key is made)
  App->>App: binding hash, request hash, manifest
  App->>Server: proof + Play Integrity token + signature + certificate chain
  Server->>Server: window, T0, binding, Play Integrity, chain, signature
```

1. **Open.** `beginCapture(attemptId, requirementId)` records the window's
   start (`T0`) and returns `captureChallenge`: 32 random bytes, unpadded
   base64url. A window stays open for 30 minutes (time on the capture screen,
   the longest recording, and its upload); an attempt may open ten an hour.
2. **Key.** The app generates a fresh P-256 signing key for this window in
   the Android Keystore, in StrongBox when the device has it and the Trusted
   Execution Environment otherwise, with
   `setAttestationChallenge(SHA-256(captureChallenge ‖ attemptId))` (the
   challenge's raw bytes, then the attempt id as UTF-8). Generation runs while
   the camera warms up. Keys from closed windows, and the single long-lived
   key earlier builds used, are deleted.
3. **Bind.** After capture the app computes the evidence binding hash
   (`verily-evidence-binding-v1`, from `verily_shared`), which
   covers kind, capture time, SHA-256, byte length, duration (zero for
   photos), and content type, so nothing vouching for one file can vouch for
   another. The Play Integrity request hash (`verily-capture-request-v2`)
   commits to the attempt, requirement, binding, and `captureChallenge`. The
   app asks Play for a token over that hash and signs the manifest
   (`verily-capture-manifest-v1`: attempt, requirement, request hash, binding)
   with the window's key, then sends the token, the manifest, the IEEE P1363
   signature, and the key's certificate chain (`captureCertificateChain`, DER,
   leaf first).

   The LeptosKit port binds the manifest's `evidenceBindingHash` to the
   SHA-256 the server stored for the uploaded file. That digest is the one
   fact the server can rebuild from evidence it accepted; capture time and
   duration do not travel with the upload, so the media binding hash above is
   not signed until they do.
4. **Verify.** The server loads the unused window, refuses proof captured
   before `T0` (two minutes of clock tolerance; `capture_predates_challenge`),
   and rebuilds the request hash and manifest from the evidence it accepted.
   The submitted manifest must equal the rebuilt bytes, and the signature must
   verify with the leaf key the attestation chain vouched for; anything else
   leaves the proof at `basic`. It then checks Play Integrity, the manifest,
   the attestation chain, and the signature with the attested key. The window
   is consumed once and records the request hash, binding, provider, and
   verdict.

The phone never says where its key lives: the key, its id, and its storage
level come only from the attestation chain, or on an iPhone from the App
Attest key the account registered.

#### Android Key Attestation

[`key_attestation/mod.rs`](../verily_verification/src/key_attestation/mod.rs)
ports the checks in Google's
[`android/keyattestation`](https://github.com/android/keyattestation) verifier
and adds Verily's policy. Its tests run that project's recorded device chains
(`verily_verification/tests/key_attestation/vectors`).

- **Chain.** Certificates chain by name and signature to a root pinned in
  `key_attestation/mod.rs`: the legacy RSA-4096 root and the ECDSA
  P-384 "Key Attestation CA1" root (signing since 1 February 2026, exclusive
  for remotely provisioned devices from 10 April 2026). A root is matched by
  name and key, never by validity, so re-issued and expired versions of the
  RSA root keep working. Every certificate but the leaf (whose dates the
  device writes) must be within its validity, except that expiry is ignored on
  factory-provisioned chains, whose keys cannot rotate.
- **Revocation.** No serial in the chain may be on Google's status list
  (`https://android.googleapis.com/attestation/status`), revoked or
  suspended. The list is cached for its `Cache-Control: max-age` less `Age`
  (at most a day). A failed refresh keeps the last list for 24 hours; with no
  usable list, attestation fails closed.
- **Extension.** Only the leaf may carry the `KeyDescription` extension, the
  strict form of "parse it from the certificate closest to the root": an
  attested key cannot extend the chain with a certificate of its own.
- **Policy.** The attestation challenge is the window's; attestation and
  KeyMint security levels agree and are TEE or StrongBox, and StrongBox only
  when the chain itself says StrongBox; verified boot is `Verified` and the
  bootloader locked; the key was generated on the device, is EC P-256, and can
  sign; the app is `fun.verily.app` signed with a certificate in
  `VERILY_ANDROID_SIGNING_CERT_SHA256`; the OS security patch is at most 12
  months old.

Refusals carry `capture_attestation_*` reason codes, which participants see
as `capture_not_verified`.

#### Apple App Attest

An iPhone cannot attest a fresh key per window the way Android can: App
Attest keys are made once per install and attested by Apple's servers, which
Apple asks apps to call rarely. So an iPhone registers one key per account and
install, then signs each window's manifest with an **assertion** by that key.

```mermaid
sequenceDiagram
  participant App
  participant Enclave as Secure Enclave (App Attest)
  participant Server
  Note over App,Server: once per account and install
  App->>Server: appAttest.beginRegistration()
  Server-->>App: challenge (32 bytes, 5 minutes, single use)
  App->>Enclave: generateKey, attestKey(clientDataHash = SHA-256(challenge))
  App->>Server: appAttest.registerKey(challengeId, keyId, attestation)
  Server->>Server: verify, store key, receipt, counter 0
  Note over App,Server: every capture
  App->>Server: beginCapture(attemptId, requirementId)
  App->>App: DCDevice.generateToken, bind token hash to manifest
  App->>Enclave: generateAssertion(clientDataHash = SHA-256(bound client data))
  App->>Server: proof + manifest + assertion + keyId + DeviceCheck token
  Server->>Server: window, binding, signature, counter > last
  Server->>Server: query durable bits, verify/refresh risk receipt, gate decision
```

- **Registration** (`appAttest.beginRegistration`, then
  `appAttest.registerKey`). The challenge is 32 random bytes for the caller
  only, valid for five minutes, used once whatever the outcome, and limited
  to ten an hour. `app_attest/mod.rs` follows Apple's
  [validation steps](https://developer.apple.com/documentation/devicecheck/validating-apps-that-connect-to-your-server):
  the attestation is CBOR with nothing after it; the credential certificate
  chains by name and signature to the pinned Apple App Attestation Root CA,
  every certificate within its validity (Apple writes three-day credential
  certificates); only the credential
  certificate may carry the nonce extension (OID `1.2.840.113635.100.8.2`),
  and it must equal `SHA-256(authData ‖ SHA-256(challenge))`; the
  certificate's key hashes to the key id the app named, which is also the
  authenticator data's credential id and its COSE key; `rpIdHash` is
  `SHA-256(TeamID.BundleID)`; the counter is zero; `aaguid` is `appattest`
  and seven zero bytes in production or `appattestdevelop` in Apple's
  sandbox, whichever the server is configured for. When the authenticator
  data reports Apple's validation category, production accepts only
  TestFlight and App Store builds, and the sandbox only development-signed
  and ad hoc builds; iOS versions that report none (iOS 18 and earlier) are
  judged on the rest.
- **Storage.** The `verily_app_attest_key` row keeps the public key, its id
  (SHA-256 of the key, hex, the same `captureKeyId` evidence rows carry),
  the environment, the certificate chain, Apple's receipt, the validation
  category and bundle version, and the last counter. A key belongs to one
  account: registering a key another account holds is refused, as Apple
  advises. Receipt creation, refresh and expiration times and the verified
  risk metric are stored with the latest verified receipt.
- **Assertion.** The proof carries the manifest, the assertion as
  `captureSignature`, and the key id as `captureAppAttestKeyId` (never with a
  certificate chain), plus the ephemeral `captureDeviceCheckToken`. The
  assertion signs `appAttestDeviceClientData(manifest, token)`: domain
  `verily-apple-device-v1`, the manifest length and bytes, and SHA-256 of the
  token. The server finds the caller's own key, checks the
  ECDSA P-256 signature over
  `SHA-256(authenticatorData ‖ SHA-256(clientData))`, the `rpIdHash`, and the
  validation category, and then, under a row lock, that the counter is larger
  than the last accepted one, which it stores. A replayed or reordered
  assertion is refused with `capture_app_attest_replayed`.
- **Fraud receipt.** Both the initial `ATTEST` and refreshed `RECEIPT` pass
  PKCS#7 signature verification and a certificate path to the pinned Apple
  Root CA - G3 (separate from the credential root). Bounded BER envelope
  decoding handles Apple's fragmented payload without rewriting signed
  payload bytes. Field 2 must equal `TeamID.BundleID`, field 12 must be at
  most five minutes old and not in the future, and field 3's credential
  certificate must contain the attested P-256 key. Only a verified `RECEIPT`
  supplies field 17, the approximate number of attested keys on this device
  in 30 days. A metric **at least 10** forces `device_activity_risk` manual
  review; it never automatically bans a device. This starting threshold
  needs tuning against legitimate reinstall and account use.
- **Refresh.** Server-to-server requests use ES256 DeviceCheck JWTs and the
  latest verified receipt at `data.appattest.apple.com`, or
  `data-development.appattest.apple.com` for sandbox keys. A ten-minute
  recurring task refreshes due rows in bounded batches; capture verification
  can refresh too. The key row lock serializes both. Neither path refreshes
  before field 19 or after field 21. Failed calls preserve the prior receipt
  and back off for one hour. Missing, expired, invalid or due-but-unrefreshed
  metrics hold automatic acceptance (`apple_device_risk_unavailable`), even
  when a previous metric was low. If prolonged downtime lets a receipt
  expire, the install needs a newly attested key; expired receipts cannot
  restore automatic verification.
- **Durable device restrictions.** `DCDevice.generateToken` supplies a fresh
  token for each assertion. Apple stores bit 0 as an **active abuse ban**
  (capture refused) and bit 1 as **review required** (manual review after
  suspected abuse). Both flags survive app reinstalls; neither is an
  identity or proof of unique personhood. Only `device-check.manage`
  operators may query/update them through `deviceCheck`, using a fresh token
  from the affected phone. Both bits are explicit on update; clearing a ban
  does not implicitly clear the review flag. Update intent and completion
  are audited, including operator, note and ephemeral token hash. An
  interrupted update must be queried before deciding its outcome.
  Participant APIs cannot choose or clear bit values. Raw tokens are never
  logged or persisted. A missing token or failed Apple query holds proof for
  review; an unsigned capture remains subject to capture-signature policy.
  DeviceCheck provides no cryptographic way to prove its token and an App
  Attest key came from the same phone: assertion binding prevents substitution
  in transit, but a compromised device can still relay a clean phone's token.
- **Credentials.** Provision a DeviceCheck-enabled Apple P-256 `.p8` key
  through Monosecret as `VERILY_DEVICE_CHECK_PRIVATE_KEY`, with its
  `VERILY_DEVICE_CHECK_KEY_ID` and `VERILY_APPLE_TEAM_ID`. Local private keys
  belong in the ignored mode-0600 `.env` via the dotenv provider; deployment
  receives environment values through Monosecret bootstrap. Never commit a
  key or resolve it per request. No credential is configured by this change;
  absent configuration holds verification honestly. HTTP clients and test
  receipt authorities are injectable. Destinations are fixed, redirects are
  disabled, responses and timeouts are bounded, and requests are not retried.
- **What it proves.** Apple vouches that a genuine Apple device running
  Verily's app holds the key in its Secure Enclave, and the assertion binds
  this window's manifest. App Attest has **no verified-boot or jailbreak
  signal**, and its key is per install rather than per window, so a valid
  assertion records `secureEnclaveAttested`, never `hardwareAttested`. A
  jailbroken device can still serve assertions; reward sizing and review
  stay the backstop.
- **On the phone.** `AppAttestCaptureKeyStore` registers lazily when the first
  window opens, keeping each account's key id in the Keychain (this device
  only; App Attest keys do not survive a restore). A phone without App Attest
  (`isSupported` false, such as the simulator) signs nothing, and the server
  applies `VERILY_CAPTURE_SIGNATURE_MODE`. Apple's `serverUnavailable` keeps
  the key for a retry; any other failure, or a key the server rejects,
  discards it so the next window starts again.

Refusals carry `capture_app_attest_*` reason codes (and
`capture_signature_invalid`), which participants see as
`capture_not_verified`. Physical-iPhone and live Apple API acceptance testing
remain outstanding; no physical iPhone was used for this implementation.
Use the [physical iPhone acceptance checklist](iphone-acceptance.md) to record
Monosecret provisioning, live receipt refresh and restrictions across reinstalls.

#### Play Integrity

`play_integrity.rs` requires a verdict for this exact request,
package, and recognised build from the last two minutes, and
`MEETS_DEVICE_INTEGRITY`. On top:

- **Strong integrity for large rewards.** Proof toward an action whose funded
  reward pays above the review threshold
  (`VERILY_REWARD_REVIEW_THRESHOLD_ATOMS`) needs `MEETS_STRONG_INTEGRITY` (a
  security patch from the last year on Android 13+), or it is refused with
  `device_integrity_not_strong`.
- **Capture risks go to a person.** An unknown app capturing the screen,
  controlling the device, or drawing overlays (`appAccessRiskVerdict`:
  `UNKNOWN_CAPTURING`, `UNKNOWN_CONTROLLING`, `UNKNOWN_OVERLAYS`) routes the
  proof to review as `device_capture_risk`; recent device activity at
  `LEVEL_3` or `LEVEL_4` routes it as `device_activity_risk`. Reviewers see
  both as `security_review`. Play-installed apps with those abilities are not
  flagged. Both signals must be enabled in the Play Console; when absent they
  flag nothing.
- **Signing certificate.** With `VERILY_ANDROID_SIGNING_CERT_SHA256` set,
  `appIntegrity.certificateSha256Digest` must include one of its digests.

#### Provenance levels

Each proof records the strongest level the server verified:

| `EvidenceProvenanceLevel` | Means                                                                                                                       |
| ------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| `basic`                   | Bound to a capture window only                                                                                              |
| `appAttested`             | Play Integrity vouched for the app and device                                                                               |
| `deviceSigned`            | A key signed the capture but its attestation was not trusted (optional mode)                                                |
| `secureEnclaveAttested`   | The account's App Attest key, in the Secure Enclave of a genuine Apple device running our app, asserted it (no boot signal) |
| `hardwareAttested`        | A fresh key in the TEE or StrongBox of a locked, verified device running our signed app, created for this window, signed it |

The evidence row keeps the manifest, signature, the attested public key and
its id, `captureKeyStorage` (`strongBox` or `trustedEnvironment` from a
trusted Android attestation, `secureEnclave` from a registered App Attest
key), the Android certificate chain (so later revocations can be checked
against past proof; an App Attest key keeps its chain on its own row), and
`captureDeviceKeyId`: the SHA-256 of the remotely provisioned attestation key
that certified the capture key. That key is hardware-bound and rotates every
few weeks, so it is the abuse gate's device pseudonym; factory-provisioned
keys are shared by a batch of devices and give none, and neither does App
Attest, whose keys are per account.

#### Configuration

- `VERILY_CAPTURE_SIGNATURE_MODE`: `optional` (default) or `required`.
  `required` means every proof carries a manifest signed by a key whose
  attestation verifies: an attested Android key or a registered App Attest
  key. `optional` records an untrusted Android attestation (an emulator, a
  debug build signed with another certificate) as `deviceSigned`; a manifest
  or signature that does not verify is refused in both modes. There is no
  untrusted App Attest signature: an assertion verifies against a registered
  key or is refused.
- `VERILY_DEVICE_INTEGRITY_MODE`: `disabled` (default) or `required`.
- `VERILY_ANDROID_SIGNING_CERT_SHA256`: hex SHA-256 of the release signing
  certificate (the Play app-signing certificate for Play builds),
  comma-separated during a rotation. Without it no attestation is trusted.
- `VERILY_APPLE_TEAM_ID`: the ten-character Apple team id (App ID prefix).
  Unset turns App Attest off: registration answers
  `AppAttestException(unavailable)` and assertions are refused.
- `VERILY_IOS_BUNDLE_ID`: the iOS bundle id (default `fun.verily.app`).
- `VERILY_APP_ATTEST_ENVIRONMENT`: `production` (default) or `development`.
  Builds from the App Store, TestFlight, or the enterprise program always use
  production; Xcode builds without the App Attest entitlement (the app sets
  none) use Apple's sandbox, which only a server running in development or
  test may accept.

A malformed value, `required` signatures without a signing certificate, or
the sandbox outside development stops startup. Production readiness (the
abuse-resistance gate) requires the first three. With signatures required,
iPhones also need `VERILY_APPLE_TEAM_ID`, or their proof is refused.

### The live spoken challenge

Video and audio proof asks the participant to say a server-chosen word while
recording, so a pre-recorded or generated clip cannot contain it. It is on by
default for video and audio, can be turned off per proof, and is never used for
photos.

1. Before recording, the app calls `issue_spoken_challenge`. The server picks a
   word from its own list of 246 short, lowercase, unambiguous words
   ([`spoken_words.rs`](../verily_verification/src/spoken_words.rs)), valid for
   15 minutes, at most five issued per proof. Once a word is bound, the call
   keeps returning that word.
2. `request_media_upload` refuses to reserve an upload for proof that needs a
   word until one is issued.
3. `submit_media_proof` binds the word that was live when the upload was
   reserved, exactly once.
4. The verifier receives the word as quoted evidence, never as an
   instruction, and reports whether it was heard. Only models that can hear
   the recording may vote on the word; the others abstain. A single
   model needs to hear it; a council needs two hearing members to agree. A
   council with fewer than two hearing members sends the proof to a person,
   never guesses.

A recording may still be uploading when its word runs out, so an unused word is
deleted seven days after it expired, when the recording could no longer be
confirmed.

## Verifiers

Each row in `evidence_decisions` records `status` (`accepted`, `rejected`,
`manual_review`), `verifier_type`, a stable `reason_code`, a short summary, and
the person who decided, if one did. A model's verdict, confidence, name and
exact version are in `evidence_verification_votes`. Participants see neither:
the app turns the reason into its own words.

| `verifier_type`                                       | Source                                                       |
| ----------------------------------------------------- | ------------------------------------------------------------ |
| `geofence`, `location-risk`                           | Location policy                                              |
| `venue-qr-verifier`                                   | Venue codes                                                  |
| `motion-deterministic`                                | Motion trace recomputed on the server                        |
| `google-play-integrity`, `android-key-attestation`    | [Capture integrity](#capture-integrity) refusals and reviews |
| `openrouter-single-model`, `openrouter-model-council` | [OpenRouter verification](openrouter-verification.md)        |
| `cloud-ai-media`                                      | [Cloud verifier contract](video-verifier-contract.md)        |
| `manual-review-fallback`                              | `VERILY_MEDIA_VERIFIER_MODE=manual-review` (the default)     |
| `human-review`, `appeal-review`                       | A Verily reviewer; for an appeal, also the action's creator  |
| `payout-value-review`                                 | A large reward that waits for a reviewer                     |
| `abuse-risk`                                          | The abuse gate                                               |
| `verily-app`, `verily-app-pull`                       | A Verily App's push confirmation or pull verdict             |
| `mediapipe-local-check`                               | A local check replayed on the server with the pinned model   |

`VERILY_MEDIA_VERIFIER_MODE` selects `manual-review` (default, needs no
secret), `openrouter`, or `cloud`. Partial configuration stops startup.

These internal codes are for audit and review. The app only ever sees the
public codes in [`verily_verification::reasons`](../verily_verification/src/reasons.rs):
views map every internal code, including any reason an App sent, onto that
set.

### Local checks replayed on the server

A video, photo, or audio requirement can carry a **local check**: something a
pinned MediaPipe model recognizes. The server runs the model over the sealed
evidence, in its own process, and that replay is what decides.

| Task      | Media          | Model (pinned)                          | Labels                                  |
| --------- | -------------- | --------------------------------------- | --------------------------------------- |
| `gesture` | photo or video | Gesture recognizer, float16 v1 (8.4 MB) | The seven canned gestures (`Thumb_Up`…) |
| `object`  | photo or video | EfficientDet-Lite0, int8 v1 (4.6 MB)    | The 80 COCO classes                     |
| `sound`   | audio          | YAMNet, float32 v1 (4.1 MB)             | A reviewed subset of AudioSet sounds    |

- **Rule.** `localCheck: {task, label, minScore, minFrames}` on the media rule:
  a label from the allow-list (`allowed_labels_for` in
  `verily_verification::local_check`), a minimum score of 0.3 to 0.99, and 1 to
  30 matching frames or audio windows (one for a photo).
- **Pinning.** Models are pinned by Google's versioned `mediapipe-models` URL,
  byte length, and SHA-256. The server opens each as `<sha256>.model` in
  `VERILY_LOCAL_CHECK_MODEL_CACHE` and checks length and digest on every load.
  The release image already holds them. Elsewhere the server downloads a
  missing model once, and never keeps one that does not match.
- **Replay.** The worker reads the sealed evidence bytes (digest and length
  re-checked; bytes that differ or cannot be read go straight to a person as
  `media_unavailable`) and decodes them with ffmpeg: a photo is one frame, a
  video 30 evenly spaced frames scaled to at most 640 px, audio 16 kHz mono PCM
  of which at most 302 s is read. In a file with several video tracks, the
  track that is measured is the one that is judged. ffmpeg runs with argument
  lists, no network, 20 seconds for each run and 90 seconds in total, bounded
  output, and a private temp directory that is always deleted.
- **Decision.** When the rule asks for nothing else, the replay decides with
  `verifier_type = mediapipe-local-check`: accepted (`local_check_matched`) when
  at least `minFrames` frames score at least `minScore` for the label,
  otherwise rejected (`local_check_not_matched`).
- **Length.** The replay also measures the recording. A match in a recording
  that is more than a second shorter or longer than the rule allows goes to a
  person (`media_duration_out_of_range`, shown to them as `recording_length`).
- **Vote.** Every replay is also kept as a vote with the model id, the model's
  SHA-256, the best score as its confidence, and how long it took.
- **More than a label.** A model that knows labels cannot hear a spoken word or
  judge what a creator described. When the rule has either, the replay is a
  vote and the AI policy or a person decides. An acceptance needs both: when
  the AI policy accepts proof that the replay did not match, that has the wrong
  length, or that could not be replayed, a person looks instead. They see the
  replay's reason, also when no AI model was there to ask. A warning about the
  proof or the prompt itself (`media_security_review_required`) is never
  replaced.
- **No replay, no acceptance.** Without a replay nothing is accepted
  automatically, so a file that is too large or cannot be decoded is not a way
  around the check. A rule with nothing but a local check goes to a person with
  the reason `mp_replay_unavailable`, and no AI model is asked. The replay's
  vote is kept either way, with the exact cause: `mp_runtime_unavailable`,
  `mp_model_download_failed`, `mp_model_digest_mismatch`,
  `mp_evidence_unreadable`, `mp_decoder_unavailable`, `mp_media_decode_failed`,
  or `mp_replay_failed`.
- **The phone is never asked.** The app does not run the check while the person
  captures, so it cannot yet say "we can't see your thumb". Whatever a phone
  reports would be advice to the person, never an input to the decision.
- **Runtime.** `mediapipe_core` loads the native MediaPipe library from
  `MEDIAPIPE_LIBRARY_PATH`. `tool/install_mediapipe.sh <directory>` installs
  the build that crate pins, checked by SHA-256, for Linux x64 and macOS arm64;
  the release image is built with the same script. The Linux libraries need
  glibc 2.38 and the libstdc++ of GCC 13 or newer, which Debian trixie
  provides. The server loads the library once and keeps it: unloading it while
  its worker threads still run crashes the process. A server that starts
  without it says so in its log and sends every local check down the
  "cannot run" path above.

#### Replay scores by host

The same pinned public fixtures, replayed with the pinned models. The Linux
column is the Rust server's replay on Linux x64 on 2026-12-24, with the library
the release image installs. The macOS column was measured on 2026-10-22 with
the same models and the server this one replaced, and has not been repeated.

| Fixture                   | Check      | macOS arm64        | Linux x64          |
| ------------------------- | ---------- | ------------------ | ------------------ |
| Thumbs-up photo           | `Thumb_Up` | 0.73               | 0.73               |
| Thumbs-up photo           | `Victory`  | 0.00               | 0.00               |
| Thumbs-up video, 2 s      | `Thumb_Up` | 0.73, 29/29 frames | 0.73, 30/30 frames |
| Cat-and-dog photo         | `dog`      | 0.89               | 0.89               |
| Cat-and-dog photo         | `cat`      | 0.82               | 0.80               |
| Cat-and-dog photo         | `bicycle`  | 0.01               | 0.01               |
| Speech clip (16 kHz mono) | `Clapping` | 0.01               | 0.01               |

Every verdict agrees; scores differ by at most 0.02 (the object detector on
`cat`), well inside the 0.3 to 0.99 range creators may set. To repeat them:

```sh
# Prints the library's path, which ends in .so on Linux and .dylib on macOS.
export MEDIAPIPE_LIBRARY_PATH="$(tool/install_mediapipe.sh .devlogs/mediapipe)"
cargo test -p verily_verification --test local_check_replay -- --ignored --nocapture
```

## Review, appeals, and moderation

- **Evidence review** (`list_review_queue`, `review_attempt`) is for the
  accounts in `reviewers`. It lists proofs that need a person, with a
  five-minute private link to the exact pinned version, and records `accepted`
  or `rejected`. Accepting the last proof completes the attempt.
- **What was measured.** A check-in, a venue code and a movement leave nothing
  to look at, so the queue says how they came out: how far the check-in was
  from the place, next to the radius and the accuracy the phone gave; how many
  movements were counted out of how many, or whether the phone was held still;
  that the code was right; that the App confirmed. For a recording with a local
  check it says whether the check matched and how long the recording runs. The
  server works these out when the proof comes in and stores them with it
  (`evidence.measurement`). They hold no coordinates and no model's score, only
  reviewers see them, and they decide nothing. Older proof says that there is
  no measurement.
- **Large rewards** always reach that queue. When every proof is accepted and
  the attempt would win a payout above the review threshold, each proof that no
  reviewer has decided gets a `payout-value-review` decision with the reason
  `high_value_payout_review`, and the attempt waits. Nothing is reserved until
  a reviewer accepts it. A creator who overturns a rejection doesn't count as
  a reviewer. An attempt that can't win the reward, because the pool is empty
  or the person has already won, isn't held.
  - A payout can still come back after its attempt verified: the reviewer who
    accepted the proof lost that role before it was sent, or the threshold was
    lowered. It then shows first in the queue, with each proof that no current
    reviewer has accepted. Once they have accepted all of it, the payout is due
    again.
  - Such a proof can only be accepted, because the attempt is verified and stays
    so. If something looks wrong, nobody accepts it, and a safety hold on the
    attempt or the account keeps the payout back. What isn't sent by the refund
    date stays with the creator.
  - Originals are deleted seven days after they came in, but not while such a
    payout waits, because the next reviewer has to see them.
    An accepted payout that only waits for a wallet doesn't keep them. If its
    reviewer loses the role after they are gone, nobody can accept the proof
    again, and the reward stays with the creator.
  - Several reviewers may share the proof of one attempt. The payout is sent
    only while each of them still has the role and an open account. That is
    checked again right before it is sent.
- **Appeals** (`submit_appeal`) let a participant contest a rejection. The
  action's creator or a Verily reviewer lists and resolves them
  (`list_review_appeals`, `resolve_appeal`), and nobody decides their own. An
  open appeal extends evidence retention up to 30 days.
- **Moderation** (`report_content`, `review_moderation_case`,
  `appeal_moderation` in `verily_backend/src/serve/moderation.rs`) takes
  reports on actions, attempts, accounts, and apps, in a fixed list of
  categories. Hate, sexual exploitation, child safety, violence, self-harm,
  dangerous activity, privacy, and fraud hold the target at once, until a
  person decides; the other categories wait without a hold. One account may
  file 20 reports a day about any one other account.
  - Once staff clear a report, its sender can't hold the same target again: a
    new report from them waits without a hold, and the same report returns the
    case that was already decided.
  - A report never holds an App by itself, because that would stop every
    person and partner who uses it. Only a staff decision does.
  - A hold on an action covers every revision. It blocks publishing, resuming,
    new attempts, new proof, and completion, and removes the action from
    discovery and from the agent tools. Participants are told only that the
    action is unavailable.
  - Reviewers see the report and its audit trail; the owner sees the decision
    but never who reported it. Nobody opens the staff view of a case they
    reported or one about themselves, and nobody decides one.
  - The owner may appeal a decision once, within seven days. The hold stays
    while they wait, and someone other than the original reviewer decides.
  - The audit trail is append-only: a trigger rejects UPDATE and DELETE.
- **Abuse gate** (`verily-abuse-v1`) compares a proof with the last 24 hours
  of proof, and with every recording ever handed in.
  - Media and motion are checked as they arrive, before a model is paid or a
    person is asked to look at them. All proof is checked again just before its
    attempt verifies, unless a Verily reviewer already accepted it. A creator
    who overturns a rejection does not skip that check. A failed check fails
    the transaction, so nothing verifies without an answer.
  - The bytes of a photo, video, recording or motion trace that already came in
    with another attempt are refused. Only the later proof is a replay, and an
    appeal cannot waive it.
  - These wait for a person: five attempts by one account in ten minutes, three
    accounts on one phone or four phones on one account in a day, eight accounts
    at one place (about a kilometre) for one action within two minutes, a
    capture whose signature never verified, media without a pinned version, and
    a capture time more than five minutes ahead or a day behind.
  - A phone is recognised only by the key id from its Android attestation,
    never by a key the phone chose. An iPhone's key belongs to one account, so
    iPhones are left to Apple's own signals.
  - Each answer is stored once under a keyed hash, with the action, the score
    and the signals, and names no account, attempt or phone. A trigger rejects
    UPDATE and DELETE.
  - `VERILY_ABUSE_RUNTIME_MODE` is `enforced` or `disabled`. Unset, production
    enforces it and development does not. When it is on, the server starts only
    with a `VERILY_ABUSE_RISK_SALT` of at least 32 bytes.

## Reading a position

`verily_app::location` reads every position the app uses:

- A place check and a creator's pin listen for up to 30 seconds. A position
  within 10 m ends the wait at once. One within 65 m starts an 8 second
  settling time, after which the most accurate position heard is used. The
  server still applies the action's own accuracy limit.
- Nearby takes the first position within 300 m, up to a minute old.
- iPhones and Macs answer through LeptosKit's location plugin. Android place
  checks and pins use `verily-capture`, which asks every location source for
  its highest accuracy in one session.
- A browser keeps one watch open for the whole read, which also asks for
  permission. `navigator.permissions` can't be trusted to say whether someone
  agreed, and a computer that isn't moving may answer only once.
- A position that software supplied ends the read, and a place check refuses
  one the platform can't vouch for. Browsers can't tell, so a browser never
  submits a place check.
- The person hears why there is no position: access is off, only an
  approximate position was shared, nothing arrived in time, or another app
  supplied it.

### A place check that doesn't count

A phone can be tens of metres out, so one bad position never costs someone
their attempt. A check from outside the area, too vague for the action's
accuracy limit, too old, or timed by a wrong clock uses up its capture window
and leaves the attempt open. The app says why, and the person checks again in a
new window with a new challenge.

- An attempt may check in from outside the area five times. The fifth is final:
  it becomes the attempt's proof and the attempt is rejected. Every such answer
  tells inside from outside, so more of them would help someone find the exact
  place or try made-up positions. A check that is too vague or badly timed is
  refused before the distance counts, so it doesn't use one up.
- The answer never says how far away the place is.
- `capture_windows` keeps the position of every check and the reason a check
  was refused, both private. The travel check compares a check inside the area
  with every other position of that person from the last 19 hours, refused ones
  included unless their time was wrong. Nobody needs longer to reach any place
  on Earth. If one is too far away for the time between the two, a person looks
  at the proof. A made-up position near the place therefore can't hide where the
  person was before, and neither can opening many attempts. A person also looks
  when someone took more than 100 checks in that time.
- A simulated position is still refused outright, and the position that counts
  is still signed by the phone.

## Nearby discovery

The Do list and map share the same signed-in catalogue. Both look at 500
active actions, apply the same opening, capacity, safety and proof filters,
and take up to 50 results. Those are the 500 closest for Nearby and the 500
newest otherwise, so a busy catalogue never hides an action next door.
`list_action_map` returns only the action
ID, a 0.005° grid cell and an optional distance for each placed result.
Actions without coordinates stay in the list. Switching views needs no
location permission.

Nearby reads one position when the participant chooses to share it, on a
phone, a Mac, or in a browser. Approximate access is enough. The app rounds
the position to a grid cell before keeping it in session state or sending
it. The server snaps both the search point and each place to that grid.
It uses only cell centres to decide which actions fall within 25 km and
to sort them nearest first. Nearby distances are rounded to 500 m. The
server does not save the search point. Discovery leaves the original
place and radius unchanged for proof checks.

`action_places.search_point` holds each place's cell centre, never the exact
point, and changes in the same write. On Postgres it is a PostGIS
`geography(Point, 4326)` with a GiST index, so PostGIS finds, orders and
measures the closest places along the WGS 84 ellipsoid. A local SQLite
database uses an R*Tree and measures the same way in Rust. The exact
`latitude` and `longitude` are private columns that only place checks read.

### The map's streets

`GET /api/map/{zoom}/{x}/{y}` answers with the streets, railways, water,
parks, buildings and place names in one square of the map, as GeoJSON. The
squares are the usual web map tiles, from zoom 0 to 14. Every feature has a
`kind`: `water`, `park` and `building` are areas, `river`, `rail`, `path`,
`minor_road` and `major_road` are lines, and `place` is a point with a `name`
and a `rank`, where 1 is the most important.

The server fetches vector tiles from a map data service and redraws them as
that GeoJSON. A phone only ever talks to Verily, so the service never learns
who looks at the map or from where. The answer is the same for everyone, sets
no cookie, and never says which actions are nearby. Verily stores nothing about
who asked for a square, but the address names it, so the request log of a proxy
or a host can hold it. The smallest square is about 2.4 km across at the
equator and 1.2 km at 60° north, where a grid cell is about 550 m tall.

| `VERILY_MAP_TILEJSON` | What happens                                                                           |
| --------------------- | -------------------------------------------------------------------------------------- |
| unset                 | Tiles come from [OpenFreeMap](https://openfreemap.org), which is free and needs no key |
| an `https` address    | Tiles come from the service that this TileJSON describes                               |
| `off`                 | Every square answers `404`, and the map is plain paper with its pins                   |

Your own service must have the
[OpenMapTiles layers](https://openmaptiles.org/schema/) and serve its tiles
from the same host as its TileJSON.

OpenFreeMap promises no uptime. The server keeps up to 48 MB of squares in
memory for a day, and answers `503` for a square that it has not kept while
the service is down. It then leaves the service alone for five seconds, whatever
square is asked for. It fetches eight squares at once, and one that waits ten
seconds for its turn also gets a `503`.
Pins do not depend on it. Set your own source before Verily relies on the map.

Every map drawn from these squares must show "© OpenMapTiles" and
"© OpenStreetMap contributors", with links to
[OpenMapTiles](https://openmaptiles.org/) and
[OpenStreetMap's copyright page](https://www.openstreetmap.org/copyright).

## AI usage without credits

Verily has no credit ledger. Model spend is bounded three ways:

- a cost policy pins the maximum cost of a call to each model, the calls and
  cost of one attempt, and the cost of any 24 hours (`VERILY_AI_*`). Without
  one, no model checks proof;
- each call is reserved against its attempt under a lock before it is sent. A
  call over a limit is not sent, and its vote abstains: a single model's proof
  goes to a person, and a council can still decide with its other votes;
- AI drafting is limited per UTC day, for each account
  (`VERILY_AI_ACTION_DRAFT_DAILY_UNITS`, two drafts at a time) and for all of
  them together (`VERILY_AI_ACTION_DRAFT_SHARED_DAILY_UNITS`). Failed work
  still counts.

See [Cost bounds](openrouter-verification.md#cost-bounds).

## Locking

Every mutation runs in a serializable transaction, and one that loses a race is
tried again. On Postgres the paths that settle proof also lock rows, always in
this order:

1. the attempt, its proof when a reviewer decides it, and the action, in one
   statement;
2. the advisory lock `payout-wallet:<account>`, so that linking a wallet and
   winning a payout never miss each other;
3. the reward pool row, then the payout row.

Capacity and the winner's rank are counted under the action's lock. SQLite takes
its one write lock when the transaction begins.

Calls to an App (event deliveries and pull checks) run outside every
transaction. The job queue leases the call, the server makes it, and a second
transaction records the result.

When an attempt settles, the same transaction queues `attempt.verified` or
`attempt.rejected` for the App behind the action, and settles the verification
request whose private action it is. The job that delivers events runs every
minute, and it also queues `payout.released` for each payout that reached its
winner since the last run.

## Schema contracts

The schema lives in `verily_backend/src/schema/` and
`verily_rewards/src/schema.rs`, with matching migrations for SQLite
(`migrations/`) and PostgreSQL with PostGIS (`migrations-postgres/`) that apply in
the order of their `registry.txt`. `#[policy(…)]` on a table limits what an
account can read and write through the database layer, mostly to its own rows.
A path that needs more, such as the review queue or a sweep, asks for it in
its own query or as the system. Triggers refuse any change to
`moderation_audit_entries` and `abuse_risk_assessments`.
