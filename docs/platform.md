# Verily for other apps

Verily is useful to people and to software. Other software uses it in three
ways, all through one concept, a **Verily App**:

1. **Third-party actions.** An App creates its own actions and verifies them
   itself, through webhooks.
2. **Verify with Verily.** An App sends a person into the Verily phone app to
   capture verified evidence (a video, a photo, audio, or a location check)
   and gets a signed receipt back.
3. **The phone-only catalog.** Verily's own action kinds, verified on the phone
   and replayed on the server. No App can fake these; they are the core of
   the product.

## Verily Apps

Any creator can register an App in Verily: open **Create**, then **Manage
Apps**. There's no API for it. Verily shows the new App's first key and its
webhook secret together, once, each with a button that copies it. For a worked
example that takes an App from registration to confirming people, see
[Create a rewarded action](create-a-rewarded-action.md#do-it-through-the-api).

| Field          | Notes                                                                              |
| -------------- | ---------------------------------------------------------------------------------- |
| Name           | Up to 80 characters, shown to participants when the App vouches for a step         |
| API keys       | `vly_…`, shown once, stored only as SHA-256 hashes, at most two active             |
| Webhook URL    | HTTPS only, up to 512 characters; receives signed events and verification calls    |
| Webhook secret | `whsec_…`, used to sign outbound requests; rotatable, shown once                   |
| Redirect URIs  | Exact-match list for deep-link returns (`https://…` or a registered custom scheme) |
| App ID         | Under **Keys** on its page; names the App in a link address and a receipt's `aud`  |
| Status         | Active, stopped for safety, or revoked; revoking is for good                       |

An App's keys, links, requests, and events also stop when its owner's account
is closed or disabled, and while Verily has stopped the App for safety, during a
review or for good.

An App belongs to one creator account. Everything it does is attributed to
that creator, including rewards it attaches to actions.

**Revoking an App.** Its keys stop working at once. Its actions aren't paused:
they leave the Do list, but their pages stay, and nobody can start them or be
confirmed. Pause them too.

**Webhook URL.** `https` on the standard port, a public host name or public IP
literal, no credentials and no fragment. Names such as `localhost`, `.local`,
`.internal`, and single-label hosts are refused, and the host must resolve only
to public addresses (no loopback, private, link-local, shared, documentation,
multicast, or reserved ranges, including IPv4 embedded in IPv6). The URL is
checked when it is saved. The addresses its host resolves to are checked on
every call, and each connection is pinned to the address that passed, so a DNS
change cannot redirect a call into a private network. Redirects are never
followed.

**Webhook secret.** Each secret is derived from a server master key and a
per-App version, so Verily stores no secret. **Rotate secret** on the App's page
bumps the version and shows the new `whsec_` value once. If the App already has a
newer secret than the page shows, for example from another tab, nothing changes
and the page says so. For 24 hours after a rotation, or until the next one, every
request carries signatures from both the new and the previous secret. While both
sign, the App's page says until when the previous one does.

**Redirect URIs.** Each is an `https://host/path?query` URL or a custom scheme
such as `com.example.app://callback`; wildcards, fragments,
whitespace, `http`, script and file schemes, and `verily:` are refused.
Matching is exact string equality.

**Calling the API.** Every App request carries `Authorization: Bearer <App key>`
and one `Verily-Timestamp` header: the current Unix time in seconds, within 300
seconds of Verily's clock. A key looks like
`vly_<16 hex digits>.<43 base64url characters>`. The part before the dot names
the key on the App's page and is safe to show. The rest is the secret. The page
also says when each key was made and last used, exact to about a minute, so check
there that nothing uses an old key any more before you revoke it.

Every route refuses a request with JSON of the same shape:
`{"error": "<code>", "message": "…"}`. Let your server act on the code. The
message tells a developer what to change. It can be reworded, and never repeats
what you sent. Some answers have more fields, which are listed with their route.
These codes mean the same on every route:

| Status | `error`                  | What to do                                                                                                                                                                                                |
| ------ | ------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 401    | `invalid_credentials`    | Send a working key. This one is missing, wrong, or revoked, or its App is revoked, or Verily has stopped the App for safety (the App's page says so), or the App's owner has no working account any more. |
| 401    | `invalid_timestamp`      | Send one `Verily-Timestamp` with the current time. Check your server's clock.                                                                                                                             |
| 404    | `unknown_path`           | Check the address. The API has no such path, and none ends in a slash.                                                                                                                                    |
| 405    | `method_not_allowed`     | Use a method from the `Allow` header.                                                                                                                                                                     |
| 408    | `timed_out`              | Send the whole request again. For 30 seconds nothing more of its body arrived.                                                                                                                            |
| 413    | `payload_too_large`      | Send a body of at most 16 KiB.                                                                                                                                                                            |
| 415    | `unsupported_media_type` | Send the body as `Content-Type: application/json`.                                                                                                                                                        |
| 422    | `invalid_json`           | Send one whole JSON object.                                                                                                                                                                               |
| 422    | `invalid_field`          | Correct the field or query parameter that the message names. It says the rule, or lists what the route takes if you sent something else.                                                                  |
| 429    | `rate_limited`           | Wait for the number of seconds in `Retry-After`.                                                                                                                                                          |
| 500    | `internal_error`         | Send the same request again later. Verily failed, and logged why.                                                                                                                                         |
| 503    | `unavailable`            | Send the same request again. Verily is busy.                                                                                                                                                              |

Each route's own codes are listed with that route below. Only
`GET /api/v1/actions` checks query parameters. An App can make 120 requests a
minute, over action reads, action writes, and confirmations together, so another
key doesn't add more. Verification requests have [their own limit](#request).

**The same for a tool.** `GET /api/v1/openapi.json` describes the API as an
OpenAPI 3.1 document: every route below with its fields, limits, answers, and
codes, and every call that Verily makes to your webhook. It needs no key. Load it
into a tool that writes a client or checks requests, or give its address to
whoever writes your integration. It names the server that you read it from, so
read it from the one that your App is on. Where a schema can't say a rule, its
description does.

## Trust tiers

Participants see which kind of proof an action asks for before they start.

| Tier                      | What the action shows                                   | What Verily vouches for                                                                   |
| ------------------------- | ------------------------------------------------------- | ----------------------------------------------------------------------------------------- |
| Phone-verified (built-in) | The proof to capture, such as **Photo** or **Be there** | The proof was captured live in Verily, signed by the device, and checked by Verily        |
| Third-party               | **App confirms**, and the App's name on the step itself | The App, authenticated by its key, said it happened. Verily does not check the act itself |

A v1 action is one or the other, never both. A third-party action can still
carry an escrowed reward: the creator is trusting their own App.

## 1. Third-party actions

### Creating actions through the API

`POST /api/v1/actions` with an App key creates a draft action owned by the
App's creator. It has the app editor's rules for dates and unsafe text, and
tighter limits, listed below. Publishing, pausing, and reward funding work as
they do for any action. A third-party action's requirements are `external`
requirements bound to the App.

```http
POST /api/v1/actions
Authorization: Bearer <App key>
Verily-Timestamp: 1791820800
Content-Type: application/json

{"actionKey":"daily-situps","title":"Daily sit-ups","description":"Twenty sit-ups, every day.","recurrence":"daily","timeZone":"Europe/London","requirements":[{"requirementKey":"situps","title":"Do the sit-ups","instructions":"Log them in the app.","verification":"push"}]}
```

- The body is strict: `actionKey`, `title` (1 to 120 characters),
  `description` (1 to 1,000 characters), `recurrence` (`once` or `daily`),
  `timeZone` (an IANA name), optional `maxVerifiedCompletions` (1 to 1,000,000),
  `opensAt`, and `closesAt` (RFC 3339 with an offset, and at most six digits after
  the second), and exactly one requirement with `requirementKey`, `title` (1 to
  120 characters), `instructions` (1 to 1,000 characters), optional `isRequired`
  (only `true`, the default), and optional `verification` (`push`, the default, or
  `pull`). The App never names an app id; the requirement is bound
  to the calling App.
- `actionKey` and `requirementKey` are 3 to 64 lowercase letters, digits, or
  hyphens, and start and end with a letter or digit.
- 201 creates a draft at revision 1. Posting its key again is a 200 that updates
  that draft and raises its revision, keeping a reward the creator added in the
  app. Only a draft can be edited, here or in the app. Posting the key of a
  published action is a 409 `invalid_state` that changes nothing, so use a new
  `actionKey`. The response is
  `{"action":{"id","actionKey","revision","status","title","recurrence","timeZone","maxVerifiedCompletions","opensAt","closesAt","publishedAt","requirements":[{"id","requirementKey","verification"}]}}`.
- `POST /api/v1/actions/<id>/publish` and `/pause` take
  `{"expectedRevision": n}` and return the same shape. Publishing raises the
  revision, and so does publishing a paused action again with this route.
  Pausing doesn't, and neither does putting a paused action live again in the
  app. Repeating a publish whose answer was lost, with the same
  `expectedRevision`, returns the live action.
- `GET /api/v1/actions/<id>` returns the same shape and changes nothing, also
  for an action made in the app that names this App. `status` is `draft`,
  `active`, `paused`, or `completed`.
- `GET /api/v1/actions` lists this App's actions, newest first, at most 50 at a
  time. The response is `{"actions":[…],"hasMore":false}`, where each action has
  the same fields as above but without the outer `action`. When `hasMore` is
  `true`, `GET /api/v1/actions?before=<id of the last one>` lists the older ones.
  `before` has to be the id of one of this App's actions.
- `GET /api/v1/actions?actionKey=<key>` finds an action by the App's own key for
  it, so an App that lost the answer to its first request can get the `id` back.
  The response has the same shape. The list holds that one action, or nothing
  when this App has none with that key. `actionKey` can't be combined with
  `before`, and there are no other parameters.
- All these reads need the App key and `Verily-Timestamp`, and no body. Every
  answer to them has `Cache-Control: no-store`.
- Rewards are not attached through the API in v1: the creator adds and funds
  them in the Verily app. Saving there raises the revision and funding doesn't,
  so read the action again before you publish it. The answer doesn't mention the
  reward. A draft whose reward was funded and has ended since is refused as
  `reward_ended`, because a published action can't get a new reward. Its creator
  can still publish it without one in the app, unless it has closed. Then post a
  new action. A paused action resumes whatever
  its reward does.
- A reward has to end at least an hour after the action opens, or nobody has time
  to earn it. The creator chooses the end and the App can move `opensAt`, so an
  update that leaves less is refused as `reward_ends_before_opening`. So is
  publishing a draft whose funded reward is over when it opens.
- Nobody can earn a reward once the action has closed. An update of a draft with a
  reward is refused as `reward_after_closing` if `closesAt` has passed, and so is
  publishing a draft whose funded reward hasn't ended. Send a later `closesAt`, or,
  once the reward is funded, use a new `actionKey` and let the creator end the
  reward of the old one in the app. A draft without a reward can be saved with a
  `closesAt` that has passed, but publishing it is refused as `draft_closed` until
  you send a later one. An action that is live already isn't held to this: you can
  still pause and resume it.
- Codes of these routes: 404 `not_found` for an action that is not this App's;
  409 `action_key_taken`, `revision_conflict`, `not_live`, `revision_completed`,
  or `invalid_state` (publishing an action that Verily has hidden for safety, or
  posting the key of a published action); 422 `unsafe_text`, `app_unavailable`
  (this App can't confirm the action as it is: `pull` without a webhook secret or
  without a webhook address that Verily allows, or an App name with a character
  that isn't allowed any more),
  `reward_not_funded`, `reward_ended`, `reward_ends_before_opening`,
  `reward_after_closing`, `draft_closed`, `reward_terms_locked` (updating a draft
  whose reward funding has started: if no money was locked, it unlocks by itself
  after a while, or sooner if the creator opens the draft in Verily a few minutes
  later), or `invalid_request` (updating a draft whose reward ends too soon: its
  creator changes the end date in the app).

### Linking participants

Verily never shares account ids. Each participant gets a pairwise **subject**
per App: `vls_` plus 22 base64url characters (128 random bits), stable until they
unlink the App, and different for every App so two Apps cannot correlate people.
Someone who unlinks the App and links it again has a new subject.

- **Link code.** The participant starts the action, taps **Show my link code**
  on the step that waits for the App, and pastes the code into the App. The code
  is their subject, so there is nothing to exchange, and it stays the same.
  Asking for it links the account, and the App needs no redirect URI. Nothing
  proves that the person who pasted a code is the one it belongs to: it only
  says whom a confirmation is for.
- **Deep link.** The App opens
  `https://verily.fun/link?app=<App ID>&redirect_uri=<registered URI>&state=…`.
  The App's page in Verily has it ready to copy for each return address, as the
  **Link address**, on the server where the App is registered. Add `&state=` and a
  random value of letters and digits to it: a `&`, `+` or `%` arrives changed unless
  it's encoded. If people can't link with a return address, for example because
  phones don't open it, the page says so instead.
  Verily checks that the redirect URI exactly matches one the App registered,
  asks the participant to confirm, then returns to
  `<redirect_uri>?code=<one-time code>&state=…`, or
  `<redirect_uri>?error=access_denied&state=…` when they decline. The App's
  backend exchanges the code for the subject:

  ```http
  POST /api/v1/links/exchange
  Authorization: Bearer <App key>
  Verily-Timestamp: 1791820800
  Content-Type: application/json

  {"code":"<code>","redirectUri":"<the same registered URI>"}
  ```

  The answer is `{"subject":"vls_…"}`. Codes expire after 5 minutes, work
  once, and are bound to the App, the account, and the redirect URI. One
  participant can get at most 20 codes per hour from the same App.
  A code that is wrong, used, expired, another App's, or sent with another
  return address answers 400 `invalid_grant`. The answer never says which of
  these it was, and doesn't use up a good code. After a 503, or when no answer
  reached you, send the same request again. In the rare case that the code was
  used all the same, that answers `invalid_grant`, and the person has to link
  once more. `state` is optional, 1 to 256
  printable ASCII characters without a backslash, which phones refuse in an
  address. It comes back unchanged, so check that it's the one you sent.

  An App can send its own id for the person along with the code, as
  `externalUserId` (1 to 128 characters). Verily keeps it with the link, and the
  answer then has `externalUserId` and a `linkId` too. If the link already has
  another one, the answer is 400 `invalid_grant`.

### Verification: push or pull

Each `external` requirement chooses how its App verifies it.

**Push (confirmations).** The App tells Verily something happened. This is
the KickJump provider contract, renamed:

```http
POST /api/v1/confirmations
Authorization: Bearer <App key>
Verily-Timestamp: 1791820800
Content-Type: application/json

{"eventId":"evt_123","action":"daily-situps","subject":"vls_ABCDEFGHIJKLMNOPQRSTUV","occurredAt":"2026-10-12T08:30:00Z"}
```

`action` is the action's key: its `actionKey`, or for an action made in the app,
the key on the App's page under **Actions this App confirms**. That list has the
50 newest actions that this App confirms.

`occurredAt` is an RFC 3339 time with an offset or `Z`, and at most six digits
after the second.

The participant must have linked the App and started the action in Verily before
`occurredAt`. The App's own creator can't be confirmed. A new event answers 202
`{"status":"accepted","eventId","attemptStatus"}`, and sending it again answers
the same with `"duplicate"`. A business rejection answers
`{"status":"rejected","eventId","error","message","duplicate"}` with one of these
codes:

- 404 `unknown_action`, `unknown_subject`, or `unknown_attempt`.
- 409 `action_unavailable` (the attempt is being reviewed or has a result, or the
  action closed after `occurredAt` and before the event arrived) or
  `no_open_pull_check`.
- 422 `occurred_at_out_of_range` (more than 24 hours ago or 5 minutes ahead),
  `occurred_outside_period` (for a daily action, its day in the action's time
  zone ended more than two hours ago or hasn't begun), `occurred_outside_window`
  (before the participant linked the App or started, before the action opened or
  after it closed, or the action is paused or full now), or
  `pull_requires_attempt`.

An event with `attempt` answers a pull check. It can come later than that, as
described below.

If the action has a reward, an event that Verily didn't ask for has to arrive
before the reward ends, whatever `occurredAt` says. A later one can still verify
the attempt, but earns nothing.

An event id is answered once. The first answer for it — accepted, or a business
rejection such as `unknown_subject` or `occurred_outside_window` — is recorded
and replayed for every retry carrying the same normalized fields (`action`,
`subject`, `occurredAt` at microsecond precision, and `attempt`). A rejection
carries `"duplicate": true` when it replays the receipt and `false` when it
records one. An accepted event is replayed only while the participant's link stays
as it was. If they have unlinked the App since, a retry answers 404
`unknown_subject`, because Verily no longer knows that subject, also after they
link the App again. If the App has added an `externalUserId` to the link since, a
retry answers 409 `event_conflict`. The attempt keeps its result. Reusing the id
with different fields is 409 `event_conflict` too. A rejection receipt keeps the decision and a fingerprint
of those fields, never the event body.

Only a decision is stored. Any other refusal below 500 leaves the id unused, so
the App can send the same event again. After a 500 or a 503 it should do that
too, with the same fields. The event may have been stored all the same, and the
answer then says what became of it. Three refusals are this route's own: 403
`account_unavailable` (the participant's or the creator's account can't be used
now), 404 `not_found` (this App can't confirm this action for this person, for
example because they are its creator), and 409 `not_ready` (Verily holds the
attempt or the action for safety).

The App's page lists the newest 50 decisions under **Confirmations**, each with
the reason in plain words and its code. Refusals stored before there were codes
have none.

An optional `"attempt": "<attempt id>"` answers a pull check that is waiting on
`pending` (below). A pull requirement accepts a push only in that form: a push
without `attempt` returns 422 `pull_requires_attempt`, an unknown attempt 404
`unknown_attempt`, and an attempt with no open check 409 `no_open_pull_check`.
It counts for as long as the check is open, also when the attempt's day is over
or the action has closed or is paused by then. If the action is full by then, the
`attemptStatus` is `capacityReached`, or `pendingReview` while a person still has
to check the attempt. `occurredAt` is when they did it, not when you answer. It
can be more than 24 hours ago, but it has to be on the attempt's own day (or it's
`occurred_outside_period`), after they linked the App and started, and between the
action's opening and closing (or it's `occurred_outside_window`).

**Pull (verification webhook).** When a participant taps **I did it** on a
pull action, Verily asks the App:

```http
POST <webhook URL>
Verily-Event: attempt.verify
Verily-Event-Id: vev_…
Verily-Signature: t=1791820800,v1=<hex HMAC-SHA256(secret, t + "." + body)>
Content-Type: application/json

{"id":"vev_…","type":"attempt.verify","attempt":"<attempt id>","action":"daily-situps","subject":"vls_…","reference":"order-1234","requestedAt":"2026-10-12T08:31:00Z"}
```

- `reference` is an optional, bounded string the participant typed (for
  example a username or order number): at most 120 letters and digits of any
  script, spaces, and `._@#:/+-`, validated server-side. It is `null` when absent; the body
  always has all seven keys.
- The App answers within 10 seconds with HTTP 200 and exactly
  `{"verdict":"accepted"|"rejected"|"pending"}`, optionally with
  `"reason":"<short code>"` matching `^[a-z0-9_]{1,64}$`. At most 4 KB is read.
- `pending` leaves the attempt waiting; the App later pushes a confirmation for
  the same attempt. Verily retries a failed call with backoff (30 s doubling,
  capped at 1 hour, at most 12 calls) and expires the check after 24 hours
  without a decisive answer, which rejects the requirement with
  `app_verification_expired`. A check that ran out of calls records no
  decision; the participant can tap again to start a new one. If the action or its
  day is over by then, they can't, and the check expires at once.
- What a participant asked in time counts, whenever the App answers within those
  24 hours. In time means that the action was open when they asked and, for a
  daily action, that its day wasn't over. After that, Verily still calls and still
  waits for a confirmation. A reward goes by when they last asked. If it hadn't
  ended then, the answer can still earn it until the refund date.
- Responses are strictly parsed. Anything else (another status, extra or
  missing fields, a timeout, a blocked host) counts as a failed call, never as
  acceptance. Decisions are recorded as `verily-app-pull`. The App's reason is
  checked, and then dropped.
- A result that comes 10 minutes or more after the participant asked is emailed
  to them, unless they turned that off. So is a question that ends without an
  answer.
- A participant can ask at most 20 times per hour per App.
- The App's page lists each question under **Webhook calls** with what the
  server answered, and why an answer didn't count.

### Outbound events

Every App webhook receives signed events with the same signature scheme:
`attempt.verified`, `attempt.rejected`, `payout.released`,
`verification_request.completed`, and `webhook.test`, which you ask for
yourself. Deliveries are durable, retried with backoff, and logged on the App's
page, which says in plain words why a call failed.

```http
POST <webhook URL>
Verily-Event: attempt.verified
Verily-Event-Id: vev_…
Verily-Delivery-Attempt: 1
Verily-Signature: t=1791820900,v1=<hex HMAC-SHA256(secret, t + "." + body)>
Content-Type: application/json

{"id":"vev_…","type":"attempt.verified","createdAt":"2026-10-12T08:31:40Z","data":{"attempt":"<attempt id>","action":"daily-situps","revision":1,"subject":"vls_…","period":"2026-10-12","status":"verified","settledAt":"2026-10-12T08:31:40Z"}}
```

- The HMAC key is the UTF-8 bytes of the whole `whsec_…` string. During a
  rotation's 24-hour overlap the header carries two `v1` entries.
  [Check it](#check-a-webhooks-signature) on every call.
- `data` by type: `attempt.verified` and `attempt.rejected` as above
  (`rejected` adds `reason`); `payout.released`
  `{"payout","attempt","action","subject","amountAtoms","mint","releasedAt"}`,
  never the recipient wallet or the release signature, either of which would
  tie a subject to an on-chain identity; `verification_request.completed`
  `{"request","status","receipt"}` with the signed receipt, which a server
  without a receipt key leaves out; `webhook.test` `{}`.
- To see whether your server gets its calls, select **Send a test** on the App's
  page. It sends a `webhook.test` event to the saved address at once, signed
  like every other event, and the page says what your server answered. A test
  gets one call and is never retried. An App can send 10 in 10 minutes.
- Events are queued only once the App has a webhook URL and an issued secret,
  and never carry evidence bytes, storage paths, coordinates, or account ids.
- Attempt and payout events go to the creator's App only for a participant who
  linked their account to it before it happened. If they unlink, or the App is
  revoked, events still waiting are dropped.
- A new event is sent within a minute. Events can arrive out of order, so
  compare `createdAt`. When an appeal changes an outcome while the old event
  still waits for the App, only the new one is sent.
- A 2xx answer within 10 seconds delivers the event; response bodies are
  ignored. Anything else is retried with the same body and id, 30 s doubling
  to at most 2 hours, up to 12 attempts, unless it's a test. Deduplicate on
  `id`. A revoked App receives nothing further.

### Check a webhook's signature

Anyone can send a request to your webhook address. Only one with a good
`Verily-Signature` comes from Verily, so check it before you do anything with the
body, for an event and for a verification call. In JavaScript, with nothing but
Node:

```js
import { createHmac, timingSafeEqual } from "node:crypto";

/**
 * Whether Verily signed `body`, a Buffer with the bytes as they arrived, within
 * five minutes of `now`. `header` is the request's Verily-Signature.
 */
export function isFromVerily(header, body, secret, now = Date.now() / 1000) {
  // Anyone can sign with an empty secret.
  if (!/^whsec_./.test(secret)) {
    throw new Error("The App's webhook secret is missing or incomplete.");
  }
  const parts = (header ?? "").split(",");
  const time = parts.find((part) => part.startsWith("t="))?.slice(2);
  if (!(Math.abs(now - Number(time)) <= 300)) {
    return false;
  }
  const signature = createHmac("sha256", secret)
    .update(`${time}.`)
    .update(body)
    .digest("hex");
  const expected = Buffer.from(`v1=${signature}`);
  // For a day after a rotation there are two signatures. One has to match.
  return parts.some((part) => {
    const given = Buffer.from(part);
    return given.length === expected.length && timingSafeEqual(given, expected);
  });
}
```

- **Use the bytes that arrived.** A body that was parsed and written again has
  another signature. In Express, for example, give this address
  `express.raw({ type: "application/json" })`, ahead of any `express.json()`.
- **The key is the whole secret**, with its `whsec_`. Never check with an empty
  one, because anyone can sign with that.
- **Refuse everything else**, for example with a 401. Verily then calls again
  later, unless it was a test, and the App's page shows what your server
  answered.

Try your own code with this call. Its secret is `whsec_example`, and your clock
has to stand at 1791820900:

```http
Verily-Signature: t=1791820900,v1=14aad89841f45a12b8ba0e797a4540419c3fa4ee07c60a197b08173be00f3ecc

{"id":"vev_example","type":"webhook.test","createdAt":"2026-10-12T16:01:40Z","data":{}}
```

The body has no line break at its end. Once your code accepts the call, and
refuses it with any other character in the body, put the App's own secret in and
select **Send a test** on the App's page.

## 2. Verify with Verily (deep links)

Any App can ask a person to prove something with the Verily phone app, the way
apps ask a wallet to sign. The flow is OAuth-shaped so nothing in a URL is
trusted:

```mermaid
sequenceDiagram
  participant AppServer as App backend
  participant AppUI as App on the phone
  participant V as Verily app
  participant API as Verily server

  AppServer->>API: POST /api/v1/verification-requests (kind, instructions, place, redirect, state)
  API-->>AppServer: requestId, url
  AppServer-->>AppUI: url
  AppUI->>V: open the url
  V->>API: load request (who is asking, for what)
  V-->>V: consent, sign in, live capture with full provenance
  V->>API: upload and verify
  V->>AppUI: redirect_uri?request_id=…&state=…&code=…
  AppUI->>AppServer: code
  AppServer->>API: POST /api/v1/verification-requests/<id>/receipt (code)
  API-->>AppServer: signed receipt
```

### Request

Register the address that people come back to first, under **Return addresses**
on the App's page. Then ask from your server, because the App key must never be
in an app or on a page:

```http
POST /api/v1/verification-requests
Authorization: Bearer <App key>
Verily-Timestamp: 1791820800
Content-Type: application/json

{"kind":"video","instructions":"Show your finished sourdough.","check":"content","shareEvidence":false,"redirectUri":"com.example.bakery://verily","expiresInSeconds":900,"state":"Jq3vT0c8mWzR"}
```

The answer is 201, and the person opens its `url`:

```json
{
  "requestId": "01a0b2c4-5d6e-7f80-9a1b-2c3d4e5f6071",
  "url": "https://verily.fun/r/01a0b2c4-5d6e-7f80-9a1b-2c3d4e5f6071",
  "appUrl": "verily://r/01a0b2c4-5d6e-7f80-9a1b-2c3d4e5f6071",
  "status": "open",
  "expiresAt": "2026-10-12T16:15:00Z"
}
```

Take that address from the answer and don't build it yourself: it's on the server
that you asked.

| Field              | Required       | Notes                                                                                            |
| ------------------ | -------------- | ------------------------------------------------------------------------------------------------ |
| `kind`             | Yes            | `video`, `photo`, `audio`, or `location`                                                         |
| `check`            | Yes            | `captureOnly` (provenance only) or `content` (Verily also checks that the instructions were met) |
| `shareEvidence`    | Yes            | `true` if the App wants to download the capture. The person sees this before they consent        |
| `redirectUri`      | Yes            | Must exactly match a registered redirect URI that phones can open (below)                        |
| `expiresInSeconds` | Yes            | 60 to 3600                                                                                       |
| `instructions`     | For `content`  | What to show, in at most 280 characters. The person reads it; passes `ModelInputSecurity`        |
| `place`            | For `location` | `{latitude, longitude, radiusMeters}`; the receipt says inside or outside, not where             |
| `liveChallenge`    | No             | `spokenWord` (the default for video and audio) or `none`                                         |
| `state`            | No             | 1 to 256 bytes of UTF-8 without control characters or `\`, returned unchanged. Always send one   |

Make `state` up anew for each request, from random characters. Keep it together
with the `requestId` for the person who is signed in to your app. It's how you
notice that somebody came back with the answer to another person's request.

The deep link carries only the request id. The Verily app loads everything
else from the server, so a forged link can only point at a real request.

If `url` opens in a browser instead, the person can read the request and decline
it there. To accept it they go on in the Verily app: the page has a button that
opens it on the same phone, or a code to scan on a computer.

The page on a computer notices within seconds what the phone did, and then has a
button back to your App as well. So a website can get people back in the browser
they came from, where it still knows their `state`. They need to be signed in there
with the same Verily account as on the phone. With another one, the page says that
somebody else answered.

- Combinations are checked: `location` is refused with `content`, with
  `spokenWord`, and with `shareEvidence` set to `true`, and `photo` with
  `spokenWord`. Leave out an optional field instead of sending null.
- Codes of this route: 422 `unsafe_text` or `redirect_uri_not_registered`.
  When one field is wrong, the answer also has a `field` that names it.
- The redirect must be one that iPhone and Android will open: an `https` page on
  a public host, or an App's own reverse-domain scheme with at least three
  parts, such as `com.example.app://done`. It can't have a port of its own, or
  `//`, `.` or `..` in its path. Quotation marks, brackets, `<`, `>`, `^`, `|` and
  backticks have to be encoded, and a parameter's name can't have brackets at
  all. After an App's own scheme, the last part of a name with dots can't begin
  with a digit, as in `com.example.app://v1.2`.
  Verily doesn't register any other address. One that was registered before this
  rule is refused here with `redirect_uri_not_registered`, because the person
  couldn't get back to the App.
- `appUrl` opens the Verily app without a detour through the browser, and does
  nothing on a phone that doesn't have it. `url` always works.
- At most 60 requests per minute per App, then 429 `rate_limited` with
  `Retry-After`. At most 20 acceptances per hour per App and person. One account
  accepts a request, once; anyone else is refused.
- `captureOnly` still runs through the media verifier, with a server-written
  prompt that only checks for a genuine live capture, so under manual review it
  waits for a person. `content` uses the instructions as the verification
  prompt.
- For a media request with a place, the Verily app submits the location
  first; otherwise the attempt can finish before the place is known and the
  receipt says `notChecked`.
- Expiry applies to open requests and to accepted ones with no proof yet, and
  the App hears about it within about a minute. If the App is revoked, a
  person who had accepted can't record anything more for it.
  Proof that arrived in time settles through verification. The Verily app
  shows how many minutes are left.
- The person comes back to `redirectUri` with `request_id`, `state` when it was
  sent, and then either `code` or `status=declined`. A registered address may be
  `https` or the App's own reverse-domain scheme. It can't already have a
  `request_id` or `status` parameter.

The App's page in Verily has this request ready to copy, under **Ask for a
proof**. Below that, **Requests for a proof** lists the newest 50, with what the
receipt of each says now. While Verily has stopped the App for safety, it shows no
results.

### Consent

Before anything is captured, Verily shows who is asking, what they want, and
exactly what will be shared, for example: "Slopper wants a live video of:
'show your finished sourdough'. Verily will share whether it passed, when it
was captured, and whether you were inside their place. Slopper will not see
your location." The person can decline, which returns `status=declined`.
If they open the link again, Verily tells them they declined it; anyone else
who opens it is told someone already answered.

### When the person comes back

The phone opens your `redirectUri` with the answer behind it. The browser on the
computer does too, if the page with the code is still open there and the person
presses its button:

```text
com.example.bakery://verily?request_id=01a0b2c4-5d6e-7f80-9a1b-2c3d4e5f6071&state=Jq3vT0c8mWzR&code=<code>
```

1. Compare `state` with the one you kept for this person. If it's another one,
   stop there: they may have followed a link that somebody else sent them.
   Otherwise go on with the `requestId` that you kept with it, not with the
   `request_id` in the address. That one can be changed to an easier request that
   they did before.
2. If it says `status=declined` and has no `code`, the person said no.
3. Otherwise, hand the `code` to your server. Within five minutes, it asks for the
   receipt of your request:

   ```http
   POST /api/v1/verification-requests/01a0b2c4-5d6e-7f80-9a1b-2c3d4e5f6071/receipt
   Authorization: Bearer <App key>
   Verily-Timestamp: 1791820900
   Content-Type: application/json

   {"code":"<code>"}
   ```

4. Read `status` in the answer, never in the address. `verified` is the only one
   that means yes. With `pendingReview`, Verily is still checking the proof, and
   sometimes a person has to. Tell people so, and wait for the
   `verification_request.completed` event, or ask again with `{}`.

**The same person can come back twice**, on their phone and on their computer. After
a no, both times say `status=declined`. Otherwise each time has a `code` of its own,
and only the newest one works. So the other one can be refused with `invalid_grant`.
That isn't a no: `{}` still gets the receipt. Like the event, that receipt doesn't
show who came back.

Don't count on anybody coming back. Somebody may close Verily right after they sent
their proof. The event tells you then, and so does asking for the receipt with `{}`,
which needs no code and no webhook.

**The link works for whoever accepts it first**, and the receipt only says that
this person proved it. If somebody passes their link on, a friend's proof makes
their request `verified`. Step 1 notices that when the friend comes back to your
app, but not when the friend sends them the address with the code. The event alone
never shows it.

When it has to be the same person each time, compare `sub` in the receipt with the
id from [linking with a deep link](#linking-participants) or from an earlier
receipt. The same `sub` means the same Verily account as before. It doesn't say
whose that is: somebody who had help from the start has the helper's id from the
start. A pasted link code doesn't prove that it's theirs either.

### Receipt

A JWS signed with Verily's receipt key (EdDSA), verifiable against
`https://verily.fun/.well-known/jwks.json`:

```json
{
  "iss": "https://verily.fun",
  "aud": "01a0b2c3-1111-7222-8333-444455556666",
  "sub": "vls_ABCDEFGHIJKLMNOPQRSTUV",
  "jti": "01a0b2c4-5d6e-7f80-9a1b-2c3d4e5f6071",
  "iat": 1791820900,
  "kind": "video",
  "status": "verified",
  "checks": {
    "liveCapture": "passed",
    "deviceIntegrity": "passed",
    "captureSignature": "passed",
    "place": "notChecked",
    "liveChallenge": "passed",
    "content": "passed"
  },
  "submittedAt": "2026-10-12T16:01:12Z",
  "evidence": {
    "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
    "mimeType": "video/mp4"
  }
}
```

- `aud` is the App ID from the App's page, and `jti` is the `requestId`. Both have
  to be yours: a receipt for another App, or for another request, says nothing
  about this one.
- `status` is `verified`, `rejected`, `pendingReview`, `declined`, or
  `expired`. A pending receipt can be fetched again; the final one is also
  delivered as a `verification_request.completed` event. A person can appeal a
  rejection to Verily for a week. If that changes the outcome, a second event with its own
  id carries the new receipt. [Which of two counts](#check-a-receipts-signature)
  is below.
- `sub` is the same `vls_…` id the App gets from a linked account. Accepting a
  request does not link an account, and the App gets the same id for that
  person's later requests. When the person disconnects the App in Verily, the
  App gets a new id the next time.
- A `declined` or `expired` receipt says `notChecked` everywhere and carries no
  `submittedAt` or `evidence`, even when a check-in was sent first.
- `submittedAt` is when the proof reached Verily, not when it was recorded.
  When `liveCapture` is `passed`, the recording was made at most 30 minutes
  before that, inside the capture window Verily opened for this request.
- With `shareEvidence` and consent, the receipt endpoint also returns a
  5-minute download URL for the pinned original. It is never in the JWS.
- Codes work once and expire after 5 minutes; receipts can always be fetched
  again with the App's key.
- The header is `{"alg":"EdDSA","typ":"JWT","kid":"<RFC 7638 thumbprint>"}`.
  The JWKS publishes the active key and every retired key, so receipts signed
  before a rotation keep verifying. To rotate, put the old public key in
  `VERILY_RECEIPT_RETIRED_PUBLIC_KEYS` (base64, separated by commas) and the new
  seed in `VERILY_RECEIPT_SIGNING_PRIVATE_KEY`.
- Each check is `passed`, `failed`, or `notChecked`; `place` is `inside`,
  `outside`, or `notChecked`. A place counts only when the check-in carries the
  phone's own signature. A person whose check-in misses can check in again, so
  `outside` means that every check-in they may take has missed; someone who
  stops before that reads `notChecked`. `sub` is omitted when nobody accepted
  or the person declined, and `evidence` appears only for media. The receipt never
  contains coordinates, storage paths, account ids, or the download URL.
- The receipt call is `POST /api/v1/verification-requests/<id>/receipt` with
  `{"code":"…"}` to redeem the code or `{}` to refetch with the key alone. It
  answers `{"requestId","status","receipt","evidence"?:{"url","expiresAt"}}`; a
  bad, used, or expired code is 400 `invalid_grant`, a request that isn't this
  App's is 404 `not_found`, a request without a result yet is 409 `not_ready`,
  and a server without a receipt key is 503 `receipts_unavailable`. While Verily
  has stopped the proof, the action or the person for safety, during a review or
  for good, the answer is 409 `not_ready` too, even for a result that was ready
  before, and after the deadline if the proof came in time. An open or
  accepted request that got no proof in time is `expired` in any case. A 409 does
  not use up the code. After any other 503, or when no answer reached you, send
  the same request again. In the rare case that the code was used all the same,
  that answers `invalid_grant`, and `{}` still gets the receipt. Finishing again
  issues a new code and invalidates the old one.

### Check a receipt's signature

A receipt that your server fetched from Verily, or got in an event whose
signature is good, comes from Verily. Check the receipt's own signature when it
reaches you any other way, for example through the phone.
In JavaScript, with nothing but Node:

```js
import { createPublicKey, verify } from "node:crypto";

/**
 * What `receipt` says, if Verily signed it for this App. `keys` is the list in
 * https://verily.fun/.well-known/jwks.json.
 */
export function readReceipt(receipt, keys, appId) {
  const [header, claims, signature, ...more] = receipt.split(".");
  if (!signature || more.length > 0) {
    throw new Error("This isn't a receipt.");
  }
  const read = (part) => JSON.parse(Buffer.from(part, "base64url").toString());
  const { alg, kid } = read(header);
  const key = keys.find((key) => key.kid === kid);
  if (
    alg !== "EdDSA" ||
    !key ||
    !verify(
      null,
      Buffer.from(`${header}.${claims}`),
      createPublicKey({ key, format: "jwk" }),
      Buffer.from(signature, "base64url"),
    )
  ) {
    throw new Error("Verily didn't sign this receipt.");
  }
  const said = read(claims);
  if (said.iss !== "https://verily.fun" || said.aud !== appId) {
    throw new Error("This receipt is for another App.");
  }
  return said;
}
```

- **Compare `jti` with the request you made**, and then read `status`. A good
  signature only says that Verily wrote it, also when it says `rejected`.
- **Keep the keys** instead of fetching them for every receipt. Fetch them again
  when none of them has the receipt's `kid`, but at most once a minute, because
  anybody can make one up. Take them only from `https://verily.fun`, never from an
  address in the receipt.
- **A receipt doesn't expire.** Of two with the same `jti`, the one with the later
  `iat` counts. It's in whole seconds, so two can have the same: then any other
  `status` counts more than `pendingReview`.

Try your own code with this receipt. It's the one above, for the App
`01a0b2c3-1111-7222-8333-444455556666`:

```js
const receipt = [
  "eyJhbGciOiJFZERTQSIsImtpZCI6ImNONXoxX1dpdFR0UnR6b1FzbEcxRDIyZHpjOWQwZ1FBVzdYSXg1UnYyTkUiLCJ0eXAiOiJKV1QifQ",
  "eyJhdWQiOiIwMWEwYjJjMy0xMTExLTcyMjItODMzMy00NDQ0NTU1NTY2NjYiLCJjaGVja3MiOnsiY2FwdHVyZVNpZ25hdHVyZSI6InBhc3NlZCIsImNvbnRlbnQiOiJwYXNzZWQiLCJkZXZpY2VJbnRlZ3JpdHkiOiJwYXNzZWQiLCJsaXZlQ2FwdHVyZSI6InBhc3NlZCIsImxpdmVDaGFsbGVuZ2UiOiJwYXNzZWQiLCJwbGFjZSI6Im5vdENoZWNrZWQifSwiZXZpZGVuY2UiOnsibWltZVR5cGUiOiJ2aWRlby9tcDQiLCJzaGEyNTYiOiI5Zjg2ZDA4MTg4NGM3ZDY1OWEyZmVhYTBjNTVhZDAxNWEzYmY0ZjFiMmIwYjgyMmNkMTVkNmMxNWIwZjAwYTA4In0sImlhdCI6MTc5MTgyMDkwMCwiaXNzIjoiaHR0cHM6Ly92ZXJpbHkuZnVuIiwianRpIjoiMDFhMGIyYzQtNWQ2ZS03ZjgwLTlhMWItMmMzZDRlNWY2MDcxIiwia2luZCI6InZpZGVvIiwic3RhdHVzIjoidmVyaWZpZWQiLCJzdWIiOiJ2bHNfQUJDREVGR0hJSktMTU5PUFFSU1RVViIsInN1Ym1pdHRlZEF0IjoiMjAyNi0xMC0xMlQxNjowMToxMloifQ",
  "WOwEvgQt2DjomD2Wdl4ZOgTwuEjiOu8uwYugKKbu7NEgprXNEEBmqjt6sb3b1tWziaQaQIOmUlOXyoUbGhk8Cw",
].join(".");
const keys = [
  {
    "kty": "OKP",
    "crv": "Ed25519",
    "alg": "EdDSA",
    "use": "sig",
    "kid": "cN5z1_WitTtRtzoQslG1D22dzc9d0gQAW7XIx5Rv2NE",
    "x": "8PIyVPUD2RKjC2o7RyQOylghCth7LEYH4U5NIuKUsYY"
  },
];
```

Once your code reads it, and refuses it after you change a character in its second
part, use the keys from `https://verily.fun`. This one is only an example, and
Verily never signs with it.

Under the hood a verification request is a private, single-use action with one
attempt, so it uses exactly the same capture, upload, provenance, and
verification pipeline as everything else. It never appears in any feed and
carries no reward in v1.

## 3. The phone-only catalog

These action kinds can only be verified by Verily on a phone. They are the
heart of the product and the reason Apps send people here.

| Kind                  | Proof                                                    | How it is checked                                     |
| --------------------- | -------------------------------------------------------- | ----------------------------------------------------- |
| Place check-in        | A fresh, accurate location fix                           | PostGIS radius, freshness, travel plausibility        |
| Venue or event code   | A QR code that only exists at the place, rotating        | Server-issued, single-use, short-lived codes          |
| Show a gesture        | Photo or short video: thumbs up, victory, open palm, …   | MP gesture recognizer, replayed on server             |
| Show a thing          | Photo or short video of an object (bicycle, dog, cup, …) | MP object detector, replayed on server                |
| Make a sound          | Audio: clapping, whistling, a bell, a dog barking, …     | MP audio classifier, replayed on server               |
| Do the reps           | Video of squats, press-ups, kick-ups, and nine more      | MP pose (and ball) tracking live, AI or person checks |
| Move the phone        | Spins, shakes, a steady hand                             | Sensor trace recomputed on the server                 |
| Describe it on camera | Video or photo with free-form instructions               | AI verifier or council, people for the hard cases     |

Every video or audio proof can add the **spoken challenge**: a word from
Verily's own list that the person says while recording, so a pre-recorded or
generated clip is hard to pass off as new.

## Local verification with MediaPipe

Simple actions are checked by MediaPipe models running through
[`mediapipe_core`](https://github.com/ifiokjr/mediapipe), following its own
rule that a result on the phone is guidance, never authorization:

1. **On the phone,** a movement is counted live while the person captures, so
   they see each rep land. Gestures, objects, and sounds are not recognized on
   the phone yet; the person records and the server checks.
2. **What a phone reports is advice.** It is never used to decide anything.
3. **On the server,** Verily replays the digest-pinned model over the evidence
   it pinned in storage (frames sampled from the video, the photo, or the
   decoded audio). That replay is the decision, recorded with
   `verifierType = mediapipe-local-check` and the model's digest.
4. **No runtime, no shortcut.** Where the server cannot run the model, the
   requirement falls back to its AI policy or to a person.

Models are pinned by URL, byte length, and SHA-256, and verified on every load.

A media requirement declares its check as
`localCheck: {task: gesture|object|sound, label, minScore 0.3–0.99, minFrames 1–30}`
(always one frame for a photo). Labels come from allow-lists the server and
the app share through `verily_shared` and `verily_verification`: the gesture recognizer's
seven canned gestures, the 80 COCO classes, and a reviewed subset of YAMNet
sounds. Because a model cannot hear a spoken word, the spoken challenge is off
by default for a local check. When a creator turns it on, or describes
something of their own, the replay is recorded as a vote and the AI policy or a
person decides. See
[verification](verification.md#local-checks-replayed-on-the-server).

## Security notes

- App keys, webhook secrets, link codes, and receipt codes are high-entropy,
  shown once where applicable, and never logged. App keys and link codes are
  stored and looked up only as SHA-256 hashes.
- Webhook calls carry no evidence bytes and no precise location. Apps learn
  what the participant consented to share, and nothing about other Apps.
- A verification request can be completed once, by one account, before it
  expires. Confirmations, action reads, and action writes are rate-limited per
  App, and pull checks per participant and App.
- An App's word is trusted only for its own `external` requirements. It can
  never satisfy a phone-only requirement, release a reward on a phone-verified
  action, or read another creator's actions.
