# Third-party proof verification

Status: cryptographic verification groundwork. There is no participant proof
submission endpoint or configured third-party source yet, and nothing in the
backend calls this code. Existing push and pull App confirmations are unchanged.
These functions must not be used as a complete action authorization check.

[`verily_verification::signed_source_proof`](../verily_verification/src/signed_source_proof.rs)
authenticates assertions from independently pinned sources. It neither proves
camera capture nor establishes that an asserted event happened in the physical
world. The source remains part of the trust model.

| Function               | Checks                                      | Against             |
| ---------------------- | ------------------------------------------- | ------------------- |
| `verify_reclaim_claim` | A Reclaim attestor's signature over a claim | A `ReclaimTemplate` |
| `verify_dkim_receipt`  | A sender domain's DKIM signature over mail  | A `ReceiptTemplate` |

Both return `Ok(())` or a `SourceProofError` naming the kind of refusal. The
error is for logs and tests; it is not participant copy.

## Open decision: the first proof source

No source has been chosen, so participants cannot use either check. The choice
decides which function gets an adapter first and what has to change in it. The
strict subsets below are deliberate, and both refuse most real-world input
today:

- **Reclaim.** Its SDK returns the values it extracted
  [inside `context`](https://docs.reclaimprotocol.org/troubleshooting/anatomy),
  and a non-empty context is refused here. An adapter for SDK proofs has to
  define which context fields it checks and which it ignores.
- **Email receipts.** Every relay adds a `Received` header, so delivered mail
  repeats it, and a repeated header is refused here. HTML or multipart bodies
  and signatures with an `i=` tag are refused too. An adapter has to start from
  a captured example of the source's real mail and widen the subset only as far
  as that example needs.

## Reclaim claims

The supported envelope contains exactly `claimData` and one hexadecimal
`signature`. `claimData` contains `provider`, `parameters`, `context`,
`identifier`, `owner`, `timestampS`, and `epoch`. A collector can normalize those
fields from a Reclaim proof; client-supplied witness metadata is not trusted.

The verifier recomputes the Keccak claim identifier and verifies the EIP-191
secp256k1 signature against a server-pinned uncompressed public key. Claims must
be at most ten minutes old and no more than one minute ahead. Only the `http`
provider, an empty context, exact expected parameters, and a low-S signature are
accepted.

The claim identifier and signed message follow the upstream
[claim implementation](https://github.com/reclaimprotocol/attestor-core/blob/main/src/utils/claims.ts).
This is verification of the attestor's claim signature, not independent replay
of the TLS transcript or verification of a zero-knowledge circuit. Attestor key
approval and rotation remain operator responsibilities.

The expected parameters must come from a reviewed source adapter. They must bind
the exact host, route, method, source-owned event identifier, event time, event
outcome, and source account identity in validated response content. Never build
them from a participant's arbitrary request parameters, use an HTTP substring
match for a structured event without reviewing its ambiguity, or treat context,
claim ownership, or proof-generation time as evidence of source account ownership
or event time. A valid signature over attacker-chosen parameters is insufficient.

## DKIM receipts

The supported subset is intentionally narrow: complete ASCII `text/plain;
charset=us-ascii`, `7bit`, MIME 1.0 messages, CRLF line endings, unique headers,
RSA-SHA256 with a pinned 2048–4096-bit public key, and `relaxed/relaxed`
canonicalization. The sender mailbox, recipient mailbox, domain, selector and
canonical body must match the server's expected values. Required signed headers
include From, To, Date, Message-ID, Subject and the MIME headers. The signature's
`t` must be within the last day or at most one minute ahead; `x`, when present,
must not have expired.

Partial-body `l` signatures, duplicate or unknown tags, duplicate headers,
oversigned headers, unsupported algorithms and MIME formats fail closed. This is
a receipt-specific subset of [RFC 6376](https://www.rfc-editor.org/rfc/rfc6376),
not a general email client. Valid mail outside that subset is also refused. Only
the signature's timestamp is checked here; adapters must check the signed event
timestamp and never substitute the mail signing time for it.

Keys are pinned independently; the function does not resolve DNS, honor supplied
Authentication-Results, or follow remote references. An operator must obtain the
correct domain/selector key through trusted DNS administration and review its
rotation or revocation before deployment. There is no automatic DNS freshness
or revocation guarantee. A source adapter also has to establish that the pinned
sender emits authoritative receipts and cannot be used to send arbitrary
user-authored text with the same identity.

Raw email submission is not zero knowledge. It discloses the receipt to Verily.
The future import flow must explain that disclosure, handle originals privately,
and never log raw mail. MIME decoding, HTML and attachments are unsupported.

## Source adapter and settlement requirements

The first source needs a concrete website response or automated receipt format,
reviewed trust anchors, and an account binding method. No generic source is
implicitly approved. Source templates must be server-owned and versioned; a
creator may select an approved template but cannot supply parsing code, match
expressions, attestors, public keys, or remote URLs.

Before exposing submission, implement and test all of these together:

- Resolve the source identity from authenticated server state, not submitted
  email addresses, usernames, unsigned context or model output.
- Authorize the participant, App, current action revision and selected template;
  enforce availability, source revocation, event time and rate limits.
- Bind the proof to a short-lived server session and retain the immutable proof
  digest and template version privately in its audit record.
- Consume the session and source event in the same database transaction as
  external requirement settlement. A source event must have one global nullifier
  across templates, accounts, actions and retries, including concurrent calls.
- Preserve existing capacity, abuse checks, reward review and payout idempotency.
  Never grant native capture or device-integrity trust to a source proof.

## Tests

[`tests/signed_source_proof.rs`](../verily_verification/tests/signed_source_proof.rs)
covers real synthetic signatures, signed content tampering, source-key mismatch,
freshness bounds, malformed input and unsafe DKIM variants. Two fixed vectors
come from other implementations: a claim signed by
[`eth-account`](https://github.com/ethereum/eth-account) and a receipt accepted
by [`dkimpy`](https://launchpad.net/dkimpy). They do not cover live provider
interoperability, account linking, database concurrency, or an end-to-end
participant flow, which are not implemented yet.
