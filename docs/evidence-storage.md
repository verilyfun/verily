# Evidence storage

Video, photo, and audio proof is stored privately, read once end to end to be
hashed and identified, pinned to an immutable version, and deleted after a
short retention window. Two storage modes share one flow:

| Mode    | Where bytes live                                    | Allowed in                                             |
| ------- | --------------------------------------------------- | ------------------------------------------------------ |
| `local` | Local filesystem storage (`LocalEvidenceStorage`)   | `development`, `test` only                             |
| `b2`    | A private, versioned Backblaze B2 bucket (S3v4 API) | Every run mode; the only one in staging and production |

`VERILY_EVIDENCE_STORAGE_MODE` may be `b2` or `local`. When it is unset,
development and test use B2 if the `VERILY_B2_*` values are present and local
storage otherwise, so a fresh checkout runs end to end with no object storage
and no secret. Staging and production always build B2 and refuse to start
without all five values; a missing secret can never fall back to local disk.

## Flow

```mermaid
sequenceDiagram
  participant App
  participant API as verily-kit
  participant DB as Postgres
  participant Store as Evidence storage
  participant Worker as Background jobs

  App->>API: request_media_upload(attempt, requirement, mime_type, byte_length)
  API->>DB: reserve one recording (a required spoken word must be live)
  API-->>App: upload plan, 5 minutes, exact size and type
  App->>Store: PUT the bytes to the signed URL
  App->>API: confirm_media_upload(reservation_id, version_id, expected_sha256_hex)
  API->>Store: read end to end
  API->>API: SHA-256, container sniff, size and type match
  API->>DB: seal reservation + immutable version_id
  App->>API: submit_media_proof(attempt_id, requirement_id, reservation_id)
  Worker->>Store: short-lived link to the pinned version only
  Worker->>DB: decision, votes, then attempt completion
```

- **Paths are server-derived:**
  `action-evidence/recordings/<attemptId>/<requirementId>/<recordingId>.<ext>`.
  A signed link shows its path to whoever opens it, so the path never holds an
  account id. Clients never choose a path, bucket, or storage id. A retake is a new
  recording with its own object, so it never shares versions with the last one.
- **One type and one size.** The B2 upload URL signs `Content-Type` and
  `Content-Length`, so storage itself refuses any other file.
- **Version pinning.** B2 versions every PUT and does not support
  `If-None-Match`, so confirmation stores the exact `x-amz-version-id` it read
  and every later reader (models, reviewers) requests that version. Local
  storage issues a synthetic version from the digest and verifies the bytes on
  read.
- **Integrity seal.** `verily_verification::evidence` checks the storage
  response against the reservation and refuses any later path, version,
  checksum, size, or type substitution. The device's binding hash commits to
  the same digest for every media kind.

## Accepted media

The allow-list in `verily_verification/src/evidence.rs` is the only
source of truth; a type absent from it can never be reserved, confirmed,
verified, or reviewed. The phone viewers in `verily_capture` repeat the path
prefix, types, and largest size, and a test beside the allow-list compares them.

| Kind  | Content types                                | Largest upload | Duration                  |
| ----- | -------------------------------------------- | -------------- | ------------------------- |
| video | `video/mp4`, `video/quicktime`, `video/webm` | 150 MiB        | Required, within the rule |
| photo | `image/jpeg`, `image/png`, `image/heic`      | 20 MiB         | Never                     |
| audio | `audio/mp4` (m4a), `audio/webm`              | 50 MiB         | Required, within the rule |

Confirmation sniffs the first 4 KiB: JPEG and PNG signatures, the EBML WebM
doctype, and ISO base media `ftyp` brands (HEIF brands, QuickTime `qt`,
audio-only `M4A`/`M4B`/`M4P`, MP4 and 3GP brands). The type the upload was
signed for, the type storage recorded, and the detected container must all
agree, or the object is deleted and the confirmation refused. Sniffing
identifies the container, not the content: the verifier still judges what the
media shows.

## Quotas and leases

| Limit                                   | Value                                 |
| --------------------------------------- | ------------------------------------- |
| Recordings per account per 24 hours     | 12                                    |
| Bytes reserved per account per 24 hours | 500 MiB                               |
| Upload URLs per proof                   | 3                                     |
| Confirmation attempts per proof         | 5                                     |
| Confirmation lease                      | 10 minutes (one inspection at a time) |
| Upload URL lifetime                     | 5 minutes                             |
| Review link lifetime                    | at most 10 minutes (5 by default)     |

Asking again for the same recording signs the same object again; a different
type or size is a new recording. All of a proof's recordings share its limits.
Once proof is submitted, nothing more can be uploaded for it.

Only one confirmation reads a proof's bytes at a time. Each one counts, whether
it passes or not, and holds a lease that lapses after ten minutes if the server
stops halfway. When two recordings of one proof arrive together, one is checked
and the other is told to try again. An upload can still be confirmed after its
URL expires. An hour before retention may delete it, the server stops signing,
confirming and accepting it, so nothing that starts in time finds its bytes
gone. A recording that was reserved before its capture window opened, beyond two
minutes for the clocks, is not proof for that window.

## Retention

Evidence is kept for 7 days. After that it stays only while somebody still
needs it:

- until a check or a reviewer has decided;
- while a large payout waits for a reviewer;
- until an hour after the time to appeal a refusal ends, which is a week after
  it, however late it came. The sweep and the limit ask the same function
  (`appeal_ends`), and the hour is for an appeal that was sent at the last
  moment and gets stored after it;
- for at most 30 days after an appeal was opened. Nobody can accept the appeal
  after that, only turn it down;
- for at most 30 days while the attempt is unfinished. That holds after the
  action has ended too, because somebody who sent all of their proof in time can
  still finish then.

When the file of an unfinished attempt goes, the person is asked for that proof
again. Otherwise they could finish the attempt with the rest, and no reviewer
could decide it. The old proof's row stays, under a key of its own, with its
digest and decisions.

`verily_backend::jobs` sweeps evidence, and recordings that never became proof,
in bounded batches via `rpc::cron`. A recording's row goes only after every
stored version of it is deleted, so a storage failure, or a list of versions
that can't be read in full, is retried. Storage that stays silent for 30 seconds
counts as a failure, and a sweep stops asking after two minutes. Decisions, digests, and audit rows
outlive the bytes.

## Backblaze setup (staging and production)

- One private (`allPrivate`) bucket per environment, with versioning on.
- A bucket-scoped application key restricted to the `action-evidence/`
  prefix, with exactly `deleteFiles`, `listBuckets`, `listFiles`,
  `readBuckets`, `readFiles`, and `writeFiles`. The server reads the bucket's
  versioning when it starts, which Backblaze refuses without `readBuckets`.
  Never reuse an account-wide key.
- Secrets: `VERILY_B2_ENDPOINT`, `VERILY_B2_REGION`, `VERILY_B2_BUCKET`,
  `VERILY_B2_KEY_ID`, `VERILY_B2_APPLICATION_KEY`, resolved through Monosecret
  (optional in development, required in staging and production).
