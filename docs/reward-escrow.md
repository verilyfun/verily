# Reward escrow

Verily lets a creator attach a reward to an action. The reward must exist
before anyone starts working for it, so it lives in escrow: the creator locks
the whole budget up front, and it can only leave escrow in two ways.

1. **To a participant**, one fixed payout per verified completion, released by
   Verily after the proof is accepted.
2. **Back to the creator**, but only after the action has ended and a refund
   delay has passed, so proof that is still in review or appeal can be paid.

Rewards are paid in a Solana SPL token (USDC by default). Paying out crypto
from an on-chain escrow avoids holding customer money, card chargebacks, and
payout rails, and makes the "the reward really exists" promise checkable by
anyone. Verily has no NFTs, no project token, and no trading: the token is only
the unit the reward is paid in.

## Roles

| Role        | Who                                     | Can                                                                |
| ----------- | --------------------------------------- | ------------------------------------------------------------------ |
| Creator     | The person who publishes the action     | Open an escrow, end it early, close it after the refund window     |
| Arbiter     | Verily's server key (Cloud KMS in prod) | Release one fixed payout per payout index, until the refund window |
| Participant | Anyone with a verified completion       | Receive a payout to their linked wallet                            |

The arbiter never holds funds and cannot change the payout amount, the token,
or the number of payouts. Each payout index can be paid once, enforced on
chain by a bitmap, so a retried or duplicated release can never pay twice.

## Program: `verily_escrow`

Built with [Pina](https://github.com/pina-rs/pina). Classic SPL Token only in
v1 (USDC is a classic token); Token-2022 extensions such as transfer fees and
hooks are out of scope until reviewed.

### Account: `RewardEscrow`

PDA with seeds `["reward-escrow", creator, pool_id]`, where `pool_id` is the
16-byte UUID of the server's reward pool row. The account starts with Pina's
one-byte `RewardEscrow` discriminator (`1`) and one-byte schema version (`0`),
then the fields below, packed in order (435 bytes in all).

| Field               | Type        | Notes                                                              |
| ------------------- | ----------- | ------------------------------------------------------------------ |
| `creator`           | Address     | Funds the escrow and receives refunds                              |
| `arbiter`           | Address     | The only key that can release payouts                              |
| `mint`              | Address     | Reward token                                                       |
| `vault`             | Address     | The escrow PDA's associated token account for `mint`               |
| `pool_id`           | `[u8; 16]`  | Server reward pool id                                              |
| `amount_per_payout` | `u64`       | Token atoms per verified completion; at least 1                    |
| `max_payouts`       | `u16`       | `1..=MAX_PAYOUTS` (2048)                                           |
| `released_count`    | `u16`       | Payouts released so far                                            |
| `expires_at`        | `i64`       | Unix seconds; no new completions are paid after this               |
| `refund_after`      | `i64`       | `expires_at + refund_delay`; creator may close from here           |
| `refund_delay`      | `u32`       | Seconds, `MIN_REFUND_DELAY..=MAX_REFUND_DELAY` (3 to 30 days)      |
| `bump`              | `u8`        | Canonical bump                                                     |
| `released`          | `[u8; 256]` | Bitmap: bit `i % 8` of byte `i / 8` set once index `i` is released |

### Instructions

| Instruction     | Signer  | Effect                                                                                                                                                                                                                                |
| --------------- | ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `OpenEscrow`    | creator | Requires `now < open_before`. Creates the escrow PDA and, idempotently, its vault ATA, then transfers `amount_per_payout × max_payouts` from the creator with `transfer_checked`, failing unless the vault gains exactly that amount. |
| `ReleasePayout` | arbiter | Requires `index < max_payouts`, the bit unset, and `now < refund_after`. Sets the bit, increments `released_count`, transfers one payout.                                                                                             |
| `EndEarly`      | creator | Moves `expires_at` to `min(expires_at, now)` and recomputes `refund_after`. It can never extend an escrow.                                                                                                                            |
| `CloseEscrow`   | creator | Allowed when `now >= refund_after` or every payout is released. Returns the vault balance, closes the vault, and closes the escrow (rent back).                                                                                       |

`OpenEscrow` also requires `expires_at` to be in the future, `refund_after` to
fit in an `i64`, `amount_per_payout × max_payouts` to fit in a `u64`, and the
arbiter to be a real key other than the creator. An escrow that is already
expired, or whose creator can release its own payouts, does not lock a reward
anyone can rely on.

`OpenEscrow` carries a deadline too, `open_before`, in Unix seconds. From that
second on it fails with `OpenDeadlinePassed` before it creates or moves
anything. A blockhash doesn't limit how late a transaction can land, because a
wallet can put in a new one before it sends. The deadline does. It isn't stored
in the escrow, because it means nothing once the escrow is open.

The vault is created with the associated token account program's idempotent
instruction. Its address is derivable by anyone, so a plain create could be
front-run by someone creating the vault first, which would block that escrow
permanently. An existing vault is accepted only when it is that address's SPL
Token account for `mint`, owned by the escrow PDA, which only this program can
sign for; tokens already in it simply join the budget.

`ReleasePayout` takes the recipient's token account, which must hold `mint`
and must not be owned by the escrow itself (a payout there could never leave,
and its index would be spent without paying anyone). The server prepends an
idempotent associated-token-account creation for the recipient, paid by
Verily's fee payer, so a participant never needs SOL to be paid. A release of
an index that is already set fails with `PayoutAlreadyReleased` even after the
refund window opens, so a retried job always learns the index was paid.

`CloseEscrow` returns the vault's whole balance, including anything sent to the
vault on top of the budget.

Events:

- `EscrowOpened { escrow, creator, arbiter, mint, vault, pool_id, amount_per_payout, max_payouts, expires_at, refund_after }`
- `PayoutReleased { escrow, pool_id, index, recipient, amount }`, where
  `recipient` is the recipient token account
- `EscrowEnded { escrow, pool_id, expires_at, refund_after }`
- `EscrowClosed { escrow, pool_id, refunded, released_count, released }`, with
  the final bitmap, so a payout job can still tell which indexes were paid
  after the account is gone

Every event names its `escrow` address. A `pool_id` is not unique on chain:
anyone can open an escrow under their own creator key with any pool id, even
with Verily's arbiter key, so a watcher must match the escrow address the
server derived, never the pool id alone.

### Invariants

- `vault` balance ≥ `amount_per_payout × (max_payouts − released_count)` while
  the escrow is open (nothing but `ReleasePayout` and `CloseEscrow` moves it).
- A payout index is released at most once.
- No payout is released at or after `refund_after`, so a creator's close can
  never race a release.
- `refund_after − expires_at ≥ MIN_REFUND_DELAY`, so proof submitted just
  before the end still has days for review and appeal.
- Every account is validated for owner, address, signer, writability, and
  mint before any transfer.

## Server flow

```mermaid
sequenceDiagram
  actor C as Creator
  participant App as Verily app
  participant API as Verily server
  participant Chain as Solana
  actor P as Participant

  C->>App: Add a reward to the action
  App->>API: prepareRewardFunding(actionId, revision)
  API-->>App: unsigned OpenEscrow transaction
  App->>Chain: sign and send with the creator's wallet
  loop until the escrow is final
    App->>API: confirmRewardFunding(actionId)
    API->>Chain: read escrow: owner, creator, arbiter, mint, amount, expiry
    API-->>App: not there yet, not final yet, or it can't arrive any more
  end
  API-->>App: funded, action can publish
  P->>API: completes the action, proof verified
  API->>API: reserve the next payout index (row-locked)
  API->>Chain: ReleasePayout(index) signed by the arbiter
  Chain-->>API: confirmed; record signature
  API-->>P: reward paid
  C->>App: Take back what is left
  App->>API: prepareRewardClose(actionId)
  API->>Chain: read escrow, vault and clock: is a close allowed?
  API-->>App: unsigned CloseEscrow transaction
  App->>Chain: sign and send with the creator's wallet
  App->>API: confirmRewardClose(actionId)
  API->>Chain: read again: the escrow is gone
  API-->>App: closed
```

- **Funding is verified from chain state, never from the client.** The
  server derives the escrow address itself and checks every field against the
  pool row before the action can publish. See [Funding](#funding).
- **Payout indexes are assigned in the database** in the same transaction that
  completes the attempt, under the pool row lock, so two completions can never
  take the same index, no account exceeds `maxWinsPerAccount`, and a retried
  completion waits for the first reservation and then returns the index it
  stored.
- **A reward is offered until it ends.** People looking for something to do see
  a reward only while its pool is funded and `expires_at` has not come. The
  creator's own list follows the same rule, and also shows a reward that still
  needs funding. A card in the catalogue leaves the amount out once every payout
  is taken, and for someone who has won the most one person can. Once a reward
  has ended, early or on its date, its terms stay locked in the editor, and
  nothing offers to fund it again.
- **Proof that arrived in time earns an index.** An accepted attempt takes one
  when the pool was funded (even if the creator has since ended it early), every
  required proof reached the server at or before `expires_at`, and
  `refund_after` has not come. The time is the server's own record of storing
  each proof. What a partner app answers counts from when the person last asked
  it, because the app has 24 hours for that. What it confirms without being asked
  counts from when that arrived. A time reported by a phone or a partner is never
  used, and proof cannot be replaced once it is sent. Later proof can still
  verify the attempt, but earns nothing.
- **An early end does not stop a release.** A reserved payout is still released
  until `refund_after`, by both the server's date and the escrow's, whether or
  not the creator signed `EndEarly`. While the pool is funded, the escrow may
  end earlier than the server recorded, because the creator can end it on chain
  alone, but never later: that would be another escrow. The server
  [notices that by itself](#looking-without-being-asked). Once the pool has
  ended, its `expires_at` is when the server ended it, or the escrow's own end if
  the creator was first, and is not compared with the escrow's any more. Every
  other term must still match.
- **Release is a durable, idempotent job.** Every try of a payout sends the
  same index, and an escrow pays an index once. That alone doesn't make a retry
  safe, because the creator may have opened the same escrow again. So a try
  first looks for the release that the one before it signed, and signs another
  one only when that one paid nothing and never will. Once an index is set, the
  job settles the payout from the bitmap. Every payout is settled from the final
  bitmap before the creator gets a transaction that removes it (see
  [Ending and closing](#ending-and-closing)). Only the server sends payouts: no
  public operation does. See
  [When a payout is tried again](#when-a-payout-is-tried-again).
- **One escrow per pool row.** Closing removes the escrow account, so the same
  creator and pool id can open a fresh escrow with an empty bitmap. The server
  never funds a pool id twice (an escrow that didn't match never funded it), and
  nothing is reserved or released once the pool is `closed`, so a stale retry can
  never pay from a later escrow.
- **A payout waits for staff.** While staff hold the winner's account or their
  attempt, nothing is sent. That is checked in the transaction that claims the
  payout, and again in the one that stores its signature, right before it is
  sent. So is the review of a large payout. The job looks again every ten
  minutes. A report that
  nobody has decided yet doesn't stop a payout, because the creator gets back
  what isn't paid in time and could file one. A hold on the action doesn't
  either.
- **No wallet, no loss.** A verified participant without a linked wallet keeps
  a reserved payout; it is released when they link one, until the refund
  window opens. An account that is closed or disabled later is still paid what
  it won, to the wallet it linked before. A large payout is an exception: what a
  reviewer accepted before is still paid, but nobody reviews the proof of an
  account that has closed, so what still waits for a reviewer isn't.
- **Valuable payouts need a person.** A payout above the review threshold
  (`VERILY_REWARD_REVIEW_THRESHOLD_ATOMS`) is only released on proof a person accepted. An attempt that would
  win one waits for a reviewer before anything is reserved, even when every
  proof was accepted automatically.

### Funding

`get_reward_support` tells anyone who is signed in what rewards are like on this
server, before they write one:

| Answer       | Rewards                                                        |
| ------------ | -------------------------------------------------------------- |
| `off`        | Nobody can fund one: every `prepare` says `rewardsUnavailable` |
| `test_money` | On devnet, or on the in-memory gateway of a debug build        |
| `real_money` | On mainnet                                                     |

It comes from the [server's gateway](#server-gateway) and says nothing else about
it. It allows nothing either: saving, funding and publishing check for
themselves. The editor offers no new reward while it's `off`, and claims nothing
while it has no answer.

The creator signs once, for the terms they saw. The app names the version of the
draft on its page, and `prepare_reward_funding` refuses any other as
`revisionConflict` before it builds a transaction. Once it has built one, the
draft can't be edited until nothing the server built can open the escrow any
more.

A wallet's answer proves nothing, and finalizing takes longer than the wallet
does, so the app then asks `confirm_reward_funding` until the server is certain.
The app asks 15 times over three minutes, less and less often, and only while the
draft is open. A little over five minutes after the wallet answered, whatever it
answered, it looks once more. Opening the draft asks again, on any device, and so
does its "Check the escrow again" button. None of these funds anything. They need no
signature, and name no version of the draft, because by then the money may be in
the escrow whatever happened to the draft since.

A reward is funded in the Android app, with a wallet app on the same phone, or in
a browser that has a wallet. That wallet has to be able to sign and send a v0
transaction on the server's cluster. To link a wallet that gets paid, it has to
sign a text, and some wallets can do only one of the two. Every other build says
where a reward is funded as soon as it has an amount. Once the draft is saved, a
browser without such a wallet leads to it on an Android phone, with a QR code on a
computer and a button on the phone itself.
`verily://actions/<id>/edit` opens the draft in the app and does nothing else, and
only its creator can read it. The page left behind reads the draft every 10
seconds while it's in view, at most 90 times a visit, and again when somebody
comes back to it. Once the phone has asked for the transaction, that page checks
as described above.

So far, only the Android app can end a reward or take back what is left, with the
wallet that funded it. So somebody who funds in a browser needs the same wallet on
an Android phone later.

Right above the button that funds a reward is what the wallet will ask: the
network, and the total that goes into escrow. Only a press on that button gives a
wallet anything. Opening a page again, checking the escrow and a wallet that turns
up late never do.

A page can be closed after the wallet sent something and before Verily knows. A
reload forgets what the page knew, so the next visit, on any device, goes by what
the server says, and that takes no signature. A draft has been `awaitingFunding`
since the server prepared its transaction, so it checks again. The server looks at
the chain [without being asked](#looking-without-being-asked) too.

| `confirm_reward_funding` says | What the chain showed                                    | Pool      |
| ----------------------------- | -------------------------------------------------------- | --------- |
| The pool                      | The escrow and its vault match at `finalized`            | `funded`  |
| The pool                      | No escrow, and what was signed can't open it any more    | `draft`   |
| `escrowNotFinal`              | The escrow is there at `confirmed`, and could be dropped | Unchanged |
| `escrowNotFound`              | No escrow, and one could still appear                    | Unchanged |
| `escrowMismatch`              | An escrow at `finalized` that isn't this pool's          | Unchanged |
| `rewardsUnavailable`          | Nothing: a read failed, or this server can't tell        | Unchanged |

A pool that is `funded` or a `draft` already is returned without reading the
chain, so a second device that still waits hears the same. One that has ended or
closed waits for no escrow: `poolNotAwaitingFunding`.

**One pool gets one escrow.** The escrow's address comes from the creator's
wallet and the pool id, so another wallet would open a second escrow and lock
the money twice. Before it builds another transaction,
`prepare_reward_funding` looks for the escrow it recorded:

- It is on chain, at `confirmed` or later: `escrowExists`. The app checks it
  and doesn't ask for a signature.
- It isn't, and the same wallet asks: a new transaction for the same address.
  The program opens an address only once, so at most one of them can land.
- It isn't, and another wallet asks: `fundingPending`, unless the first
  transaction can no longer open its escrow. That is so when one finalized read
  shows no escrow and a clock at or past the pool's `funding_open_before`.

Each transaction carries a deadline as its `open_before`: five minutes after the
chain's clock at the last finalized slot when it was built. The server's own
clock plays no part. `funding_open_before` is the latest deadline of the
transactions built for the recorded escrow. It only grows while that escrow is
recorded, because the wallet can still send any of them. A pool without one was
prepared before the server kept it. Its `expires_at` counts instead, because the
program opens nothing from then on either. A read that fails refuses too.

The read is a proof because the program reads the same clock, and that clock
never goes back. Once a finalized slot is at or past the deadline without the
escrow, every later slot is too. It doesn't matter how late the wallet is
approved, or whether it puts a new blockhash into the transaction first.

**A funding that lapsed leaves an ordinary draft.** When `confirm_reward_funding`
finds the same proof, it puts the pool back to `draft`, under the pool's row lock
and only if the pool is still the one it compared with the chain. The wallet, the
escrow's address and `funding_open_before` are cleared. The pool's id, its terms
and the draft's revision stay, because the draft still says what everyone read.
So its creator can change it, take the reward off, or fund it from any wallet,
and so can an App or an agent update it. No payout can exist by then: only a pool
that was funded gives them out, and such a pool never waits for an escrow again.

Only a read of the chain unlocks a draft. Saving one never takes one, so it works
while the chain is out of reach, and until then an App still gets
`reward_terms_locked`. If the creator never opens the draft again, the server
[looks by itself](#looking-without-being-asked). A reward whose `expires_at` has
passed can't be funded: `prepare_reward_funding` answers `poolEnded`, and the app
asks for a later date. One that is over by the time its action opens can't be
funded either, and a draft with one can't be published: both answer
`rewardEndsBeforeOpening`, which a save also gives when less than an hour is left
between the two. Once `closes_at` has passed, a save, funding and publishing
answer `rewardAfterClosing`. A funded draft keeps its dates, also after its reward
has ended, and publishing it answers `poolEnded` then. So its creator ends the
reward and posts another action. A draft whose App can't confirm it can't be
published, so it can't be funded either: `prepare_reward_funding` answers
`appUnavailable`, also for a pool that already waits for its escrow. While a draft
is held for safety, both answer `safetyHold`. None of these rules ever keeps a
reward from being confirmed, ended or closed. The ones about dates don't keep a
paused action from resuming.

**An escrow that doesn't match gives its money back.** `confirm_reward_funding`
refuses it, so nobody ever earns anything from it, and the pool keeps waiting.
The money is still the creator's, so the draft says what is in that escrow and
offers what the program allows: end it early while it runs, and take the money
back from its refund date. Without the first step that could take months. These
are operations of [Ending and closing](#ending-and-closing), with other rules:

- It is only for a pool that is `awaitingFunding`, on its own network. The
  account at the recorded address must be the program's, decode, derive to that
  address from its own creator and pool id, count what its bitmap has set, and
  name the recorded wallet as its creator. Any other account, and an escrow that
  matches and only isn't recorded yet, is answered as if this didn't exist:
  `NotFunded`, `poolEnded` and `poolNotFunded`. `confirm_reward_funding` and this
  path ask the same function whether an escrow matches, so one of them always
  says no.
- Ending it is a request of its own, `end_mismatched_escrow`, and
  `end_reward_early` stays only for a reward that was funded. That one ends the
  reward before the wallet is asked, and a request that names only the action
  can't say which of the two its creator agreed to.
- Both transactions are built from the escrow on chain, and its own dates and
  the cluster's clock decide when each is offered. Nothing is stored: the row
  never described that escrow, so its terms and dates stay.
- It can hold another token than the reward pays. Its vault is then not the one
  the server derives, so the server reads the account again together with the
  vault it names, in one finalized request. Verily doesn't know that token, so
  `mismatch.other_token` is set, the amounts have no label, and the app says that
  there is money without saying how much.
- Once the escrow is gone at `finalized`, `confirm_reward_funding` makes the pool
  an ordinary draft, by the proof and the code of a funding that lapsed. A pool
  without a `funding_open_before` waits until its `expires_at` for that.

"Doesn't match" means what this server compares today, its arbiter included. A
fault or a wrong setting on our side can make a good escrow a mismatch, and
fixing it makes the escrow match again. That can happen at any time, also while
the creator's wallet is open, and then another device, or this one, funds the
reward with it. `end_mismatched_escrow` answers `poolEnded` from then on, and the
reward stays as it is. `prepare_reward_close` needs no request of its own: the
program allows a close only when everyone has been paid or from the refund date,
and from then on it pays nobody, so no close takes money that could still go to
somebody else.

The app asks the server once more before it opens the wallet, but only to spare
the creator that. What protects the reward is the server's answer afterwards.
When either one says that the escrow has changed, the app reads it again, says
that nothing was signed, and shows what is true now.

Between that answer and the approval in the wallet, the reward can still be
funded. The creator then ends an escrow that has just started to count. Nothing
stored says so until the server [looks by itself](#looking-without-being-asked),
as for any end that was signed without Verily. Until then the escrow's own dates
decide what the program still pays.

An escrow has the same address on every Solana network, so its absence counts
only on the network the pool was prepared for. A server set to another cluster
or mint than the pool's, or one that hasn't verified its own network yet, reads
nothing. For a `funded` or `ended` pool it answers `rewardsUnavailable`. For one
that still waits for its escrow, only `confirm_reward_funding` does.
`get_reward_escrow`, `end_mismatched_escrow` and `prepare_reward_close` answer as
if no escrow were there: `NotFunded`, `poolEnded` and `poolNotFunded`.

The rule covers every transaction the server builds. A creator can still build
one of their own, with another deadline or other terms, and lock their money in
an escrow the server doesn't look for. It stays there until its own refund date,
when only that wallet can take it back.

### Ending and closing

A pool is `draft`, `awaitingFunding`, `funded`, `ended` or `closed`. Ending is
optional: a `funded` pool whose dates pass is closed the same way.

| Operation               | Stored change                                              | Chain read first                                         |
| ----------------------- | ---------------------------------------------------------- | -------------------------------------------------------- |
| `end_reward_early`      | `funded` → `ended`, now or at the escrow's own earlier end | Escrow, vault and clock                                  |
| `end_mismatched_escrow` | None                                                       | Escrow, vault and clock: the program would allow an end  |
| `get_reward_escrow`     | None                                                       | Escrow, vault and clock                                  |
| `prepare_reward_close`  | Last payout statuses; earlier dates from the escrow        | Escrow, vault and clock: the program would allow a close |
| `confirm_reward_close`  | `funded` or `ended` → `closed`                             | Escrow, vault and clock: the escrow is gone              |

Only the action's creator can call them. An action without a reward has no
escrow to read, so `get_reward_escrow` answers `NotFunded`, as it does before
the money is there. `end_mismatched_escrow` is only for a pool that is
`awaitingFunding` and has [an escrow that doesn't match](#funding). For such a
pool, `get_reward_escrow` and `prepare_reward_close` read that escrow too, and
store nothing.

A refused read changes nothing, and its code says why:

- `rewardsUnavailable`: the read failed, or the escrow is missing at a time when
  the program could not have closed it, so the node is behind. A `funded` or
  `ended` pool on another network, or in another token, than the server uses now
  gets this too, and then nothing is read at all: an escrow has the same address
  on every network, so after a move an empty address says nothing about the
  pool, and a close recorded from it could not be undone.
- `escrowMismatch`: something is there, and it is not this pool's escrow or
  contradicts itself, such as a count of paid payouts that differs from the
  bitmap.

- **The escrow's dates decide, not the stored ones.** They differ when the
  creator ended the escrow on chain and the server hasn't noticed yet (the
  escrow is earlier) and when the server ended the pool and the creator never
  signed (the escrow is later). The close is offered from the escrow's own
  `refund_after`, by the cluster's own clock, read in the same request.
- **An end that the creator signed first counts.** If the escrow has already
  ended on chain, `end_reward_early` stores that end and not a later one, because
  nothing corrects an `ended` pool before the close. An answer that isn't certain
  doesn't keep a reward running: it ends now. Once the escrow is gone the answer
  is `escrowClosed` and nothing is stored, and the app goes on to
  `confirm_reward_close`.
- **An end that was never signed can be asked for again.** The pool is `ended`
  from the first call, so later proof earns nothing either way, but the money
  comes back only after the escrow's own dates. `end_reward_early` returns the
  transaction again for as long as it would still end the escrow. The stored
  window never moves a second time, and the program keeps the earlier end.
- **A reserved payout does not hold the creator's money back.** From
  `refund_after` on the program pays nobody, so waiting would help nobody. A
  payout that was not released by then expires, whether it was waiting for a
  wallet, for a person's review, or for a retry.
- **What the creator is shown as owed is what can still be paid.** A payout
  counts until it expires, a failed one included, but only before the server's
  own `refund_after`: only its arbiter can release, and it stops there. After an
  end that was never signed the escrow's date is later, so from the server's
  date on the whole balance is shown as coming back, on the escrow's date. A
  payout that was released counts until `finalized` shows it.
- **Payouts are settled before the creator signs.** From the finalized slot
  that allows a close, the bitmap cannot change any more, and the close deletes
  it. `prepare_reward_close` marks each payout `released` if its bit is set,
  whatever the server last heard, and `expired` if not. If the escrow ended
  before the stored dates, the pool takes its dates over, so nothing more is
  reserved from an escrow that won't pay. Its status stays.
- **A close is recorded only when the escrow is gone at `finalized`.** The
  client sends no signature, because nothing it says would count. See
  [What is verified from chain](#what-is-verified-from-chain) for what does.
- **After a close** the pool keeps its payouts and its history, and offers,
  reserves and releases nothing. The action itself can stay live or go live
  again without a reward.
- **An account stays open while its reward is in escrow.** Only a creator who can
  sign in gets the transaction that returns the money, so `close_account`
  refuses a plain `DELETE` first, by the stored status and without reading the
  chain. `funded`, `ended` and a status the server can't read are refused with
  `rewardInEscrow`, even when everyone was paid, because the SOL deposit still
  comes back. `awaitingFunding` doesn't say whether the creator sent the
  transaction, so `rewardMayBeInEscrow` tells them to check their wallet. `draft`
  and `closed` hold nothing.
- **Nobody is locked in.** `DELETE ANYWAY` closes the account all the same, for
  someone who lost the wallet they paid with or doesn't want to wait. They give
  up what is left in the escrow: Verily no longer builds the transaction that
  returns it. Payouts people earned don't depend on the creator's account. They
  are released until the refund date as before. One that is held needs a reviewer
  whose own account is open.

If the creator closes on chain without asking the server first, the final bitmap
is gone. A payout for which a release was signed then keeps its status until the
payout job has found out from the signature whether it paid. Any other payout
that isn't settled expires, because nothing was sent for it.

### Looking without being asked

A creator can end or close an escrow without Verily, or sign for one and never
open the app again. So once a minute the server looks at the chain for the pools
that could have changed that way, and records only what is certain:

| Pool              | What the chain showed at `finalized`             | Stored change                             |
| ----------------- | ------------------------------------------------ | ----------------------------------------- |
| `funded`          | The escrow ends earlier than the pool            | `ended`, with the escrow's dates          |
| `funded`          | No escrow, when the program could have closed it | `ended` now, and nothing more is reserved |
| `awaitingFunding` | What `confirm_reward_funding` acts on            | The same: `funded`, or a `draft` again    |
| Any               | Anything else                                    | None                                      |

- **The rules are those of the creator's own requests**: the same reads, the
  same proof that an escrow is gone, and the same row locks. So it doesn't matter
  who is first, the app, this job or the same job on another server. No lock is
  held while the chain is read.
- **It settles no payout.** One that is reserved stays reserved, and after an
  early end the program pays it until the refund date. When the escrow is gone,
  only `confirm_reward_close` closes the pool and settles what is left. The
  payout job still finds out what became of a release that was signed before.
- **A look is one request for one pool**, and a second one when no escrow is
  there. One run looks at no more than 50 pools, starting with those
  that have waited longest, and at none twice within five minutes. So up to 300
  pools are each seen about every six minutes, 1,000 about every 20, and the chain
  gets at most 100 requests a minute. An escrow that never matches waits its turn
  like the others.
- **The app goes first.** A pool is left alone for two minutes after its creator
  asked for the transaction.
- **When the chain doesn't answer, the run stops.** The next one starts with the
  pools it didn't get to. The one it stopped at has had its turn and goes to the
  back, so a pool that can never be read doesn't hold up the others. A server
  whose rewards are off, or that hasn't verified its network, asks nothing.

Until it has looked, a reward that ended on chain is still offered.

## Server gateway

The server reaches the program only through the `Gateway` in
`verily_rewards/src/gateway.rs`. `VERILY_REWARD_ESCROW_MODE` picks
the implementation:

| Mode       | Gateway                                 | Where                               |
| ---------- | --------------------------------------- | ----------------------------------- |
| `disabled` | Refuses every call; rewards fail closed | The default everywhere              |
| `solana`   | `SolanaGateway`                         | Devnet; mainnet only as noted below |

There is no other mode. `verily_rewards/src/config.rs` refuses any other value,
`local-development` included, and a release server leaves rewards disabled for
anything but `solana`. Debug builds and tests install an in-memory gateway in
code instead. It moves nothing, and staging and production refuse it.

`SolanaGateway` (`verily_rewards/src/chain.rs`) is built directly
on `pina-rs/solana_kit` and `verily_rewards::custody` (Google Cloud KMS
Ed25519 in staging/production, devnet-only local keypairs in development).
Startup (`verily_rewards/src/config.rs`) validates the settings
before the server accepts traffic, and an invalid one stops startup. The server
then asks the network and the keys themselves, in the background
(`verily_rewards/src/startup.rs`).

Rewards stay off until those answers are right: nobody can fund one, and nothing
is paid out. The rest of the server works meanwhile. The log tells the two
reasons apart:

- **No answer** is a warning (`rewards are off for now`), and from the sixth
  time on an error. The server asks again after 5 seconds, then after ever longer
  waits of up to 5 minutes.
- **A wrong answer** is an error (`rewards are off until their configuration is
  corrected`). Someone has to correct a setting, a permission in Google Cloud, or
  the deployed program. The server asks again every hour. A changed setting needs
  a restart.

### Keys

Two Verily keys sign, and they must be different keys:

- The **arbiter** signs only `ReleasePayout`. It is recorded in every escrow.
- The **fee payer** pays transaction fees and the recipient's token-account
  rent, so a participant never needs SOL to be paid.

Creators sign their own `OpenEscrow`, `EndEarly` and `CloseEscrow`: the server
builds an unsigned v0 transaction with the creator as fee payer and only signer,
and the creator's wallet signs and sends it. The Android app asks it through Mobile
Wallet Adapter, and a browser through the Wallet Standard
(`solana:signAndSendTransaction`), so far only for `OpenEscrow`. Neither ever sends
it for the wallet. Verily's keys never appear in a creator's transaction.

A browser hands over only a transaction that it can read and that the chosen account
alone has to sign. What the wallet gives back has to be that account's signature
over exactly those bytes. Some wallets add instructions of their own before they
sign, so any other signature counts as no answer: the chain decides, and the
server compares the escrow with the reward before it calls anything funded.

A wallet that answers with an error may still have sent it. So may one in a browser
that answers with something else, or not within two minutes. Nothing was sent only
when the wallet never got the transaction or says that it, or its person, turned it
down. In every other case the app reads the chain before it offers another
signature.

`CloseEscrow` pays into a token account of the creator's, and they may have
closed the one they paid from. So its transaction is
`[CreateIdempotent(creator ATA, payer = creator), CloseEscrow]`. The program
checks only that account's mint. The creation also fails when the account at that
address no longer belongs to the creator, so the refund cannot go to anyone
else.

| Keys set        | Custody                                                              | Allowed                                                          |
| --------------- | -------------------------------------------------------------------- | ---------------------------------------------------------------- |
| Both KMS keys   | Cloud KMS Ed25519 key versions; the key bytes never reach the server | Every run mode; the only option for staging, production, mainnet |
| Arbiter keypair | Solana CLI keypair JSON from Monosecret secrets                      | Code in the development or test run mode, on devnet; no server   |

No server starts with a local keypair today: a debug build always uses the
pretend chain, and a release build runs in the production mode, which refuses
one. A run against devnet therefore needs a release build with both KMS keys.

Without any key, rewards stay off and the log says so: nobody can fund one that
this server couldn't pay out.

Both modes pin each key's public address. A local keypair must be internally
consistent and match its pinned address. A KMS key must report the pinned
public key, prove possession by signing a fresh random challenge at startup,
and every signature KMS returns is verified locally before it is attached.

### Configuration

| Variable                                                                              | Meaning                                                                                                                                                 |
| ------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `VERILY_REWARD_ESCROW_MODE=solana`                                                    | Selects the Solana gateway.                                                                                                                             |
| `VERILY_REWARD_CLUSTER`                                                               | `devnet` or `mainnet`.                                                                                                                                  |
| `VERILY_REWARD_SOLANA_RPC_URL` (secret)                                               | HTTPS without credentials in the authority; plain HTTP only for a loopback validator in development and test. Never logged: providers embed keys in it. |
| `VERILY_REWARD_ARBITER_ADDRESS`, `VERILY_REWARD_FEE_PAYER_ADDRESS`                    | Pinned public keys.                                                                                                                                     |
| `VERILY_REWARD_ARBITER_KEYPAIR`, `VERILY_REWARD_FEE_PAYER_KEYPAIR` (secrets)          | Local keypairs, development and test only. Without a fee payer's, the arbiter pays the fees too.                                                        |
| `VERILY_REWARD_ARBITER_KMS_KEY`, `VERILY_REWARD_FEE_PAYER_KMS_KEY`                    | `projects/…/cryptoKeyVersions/N` resource names. Set both, with different keys: a server with only one of them doesn't start.                           |
| `VERILY_REWARD_KMS_CREDENTIALS_FILE` or `VERILY_REWARD_KMS_CREDENTIALS_JSON` (secret) | Exactly one service-account source; a file must be `0600`.                                                                                              |
| `VERILY_REWARD_REVIEW_THRESHOLD_ATOMS`                                                | A payout above this needs proof that a person accepted.                                                                                                 |
| `VERILY_REWARD_SOLANA_GENESIS_HASH`                                                   | Development and test only, for a local validator on devnet settings. Otherwise the cluster's pinned genesis hash is required.                           |
| `VERILY_REWARD_ESCROW_PROGRAM_ID`                                                     | Optional. Anything other than the generated client's program id is refused outside development and test.                                                |
| `VERILY_REWARD_MAINNET_ENABLED`                                                       | Exactly `true` to allow mainnet, and only in the production run mode with KMS custody.                                                                  |

A production server with rewards on also needs
[Play Integrity](verification.md#play-integrity) if it accepts Android captures,
or it refuses to start.

**Mainnet has not been reviewed for real money.** The program, this gateway,
and its custody have had no external audit; the mainnet flag exists so that
enabling it is a reviewed, deliberate deployment change, not a default.

### What is verified from chain

- **At startup**, at `finalized`: the RPC endpoint's genesis hash is the
  cluster's pinned hash, the escrow program account is executable, and the
  reward mint is a classic SPL Token mint (owner, exact size, initialized)
  with the expected decimals. Each signing key must sign a fresh challenge. Mints come only from the per-cluster allow-list
  (devnet and mainnet USDC); a pool for another mint or cluster is refused.
- **Funding**, at `finalized`, because a published reward cannot be taken back
  from participants if its funding block were dropped. `confirmed` is read too,
  but only to say that the escrow is on its way. The escrow is read at
  the address the server derives itself; its owner must be the program; the
  data must be exactly 435 bytes with the `RewardEscrow` discriminator and
  schema version; the address must re-derive from the stored creator and pool
  id with the stored, canonical bump; and the stored invariants must hold
  (`released_count ≤ max_payouts`, `refund_after = expires_at + refund_delay`,
  bounds). The pool service then compares creator, arbiter, mint, pool id,
  amount, payout count, expiry, refund window, refund delay, and
  `released_count = 0`, and requires the vault balance to cover the whole
  budget. The reported balance is what the escrow can actually pay: zero when
  the vault is missing, is not the escrow's associated token account for its
  mint, is not an SPL Token account of that mint owned by the escrow, or is
  frozen.
- **Release**: the pool must belong to the cluster and mint this server uses,
  because an escrow has the same address on every network. The escrow must still
  be the pool's (same creator, arbiter, mint, vault, pool id, and immutable
  terms) and must never show fewer releases than the server recorded, which
  would mean a fresh escrow was opened at the same address after this one
  closed. Both are checked at `finalized` and again at `confirmed`, which is
  what a release acts on. Finalized state is some seconds behind, so only
  releases older than a minute have to show there. An index already set is
  settled without sending. Otherwise the gateway sends
  `[CreateIdempotent(recipient ATA, payer = fee payer), ReleasePayout(index)]`
  signed by the fee payer and the arbiter, with preflight, and the payout is
  released once that signature is `confirmed` without error, within a bounded
  wait. A failure counts only once it is `confirmed` too.
- **The released bitmap** is read at `finalized`, because the payout job marks
  a payout paid on it without a signature of its own. When the escrow account
  is gone, the bitmap is unknown: it lives only in the `EscrowClosed` event,
  which the server does not record yet. The payout job never marks a payout paid
  on an unknown.
- **Closing**, at `finalized`: the escrow, its vault and the cluster's clock are
  read in one request, so they describe one slot of one node. An escrow that is
  there must be the pool's, with every check a release makes, except that its
  arbiter is compared with the one stored at funding: a new arbiter must not
  strand a creator's money. Its `released_count` must also be the number of bits
  set below `max_payouts`, with none above: the count decides whether a close is
  allowed, the bitmap which payouts were paid, and `ReleasePayout` changes both
  together. An escrow that is not there counts as closed only when all of this
  holds, because a missing account does not say why:
  - the server read this escrow at `finalized` before, at the address it still
    derives from the stored creator and pool id. A pool that was never funded
    is `poolNotFunded`, unless it has
    [an escrow that doesn't match](#funding);
  - only `CloseEscrow` removes such an account, only its creator can sign that,
    and it always pays the creator;
  - by that slot's own clock the program could have allowed the close: the
    refund delay has passed since the server saw the escrow funded (or since
    its own end, if that was sooner), or every index was reserved. This is what
    catches a node that is behind, or that lost the account;
  - a second read, at `confirmed`, finds nothing there either. What follows from
    a close can't be undone, so one answer that misses the account isn't enough.
- Custom error codes are attributed through the logs: the escrow's codes
  overlap SPL Token's, so a code counts as the escrow's only when the
  innermost failing program in the logs is the escrow program. A refused
  preflight carries those logs. For a transaction that landed and failed, the
  server fetches them.

### Release outcomes

A payout counts as released once its transaction is confirmed, or once the
finalized bitmap shows its index. Everything else is a failure with a stable
code (`ReleaseCode` in `verily_rewards/src/decide.rs`), and never RPC or
provider text. A retry always uses the same index.

The signature of a release is stored before it is sent. Every later try looks
for that transaction first. If it paid, the payout is settled with it. While it
may still land, or Solana doesn't answer, nothing else is sent. Only once its
blockhash has expired without it landing, or it landed and failed, does the
server read the escrow and sign another one. That look comes before anything
that may hold the payout, such as a missing review or staff, because no hold
undoes a payment. It also goes on after the refund date, when nothing is sent
any more: the payout is released if the transaction paid it, and expires if not.
The bitmap alone can't promise that nothing is paid twice: after the last
payout, the creator may close the escrow and open the same one again, and the
new one shows nothing as paid. The node has to keep its transaction history for
as long as the server may take to look, which is a day at most unless it is off
for longer.

An endpoint may answer from several nodes, and one of them may lag behind. So
two answers count only when the node is known to be recent enough:

- **"It never landed"** counts only from a node that has reached the slot at
  which the blockhash had expired in finalized state. Every block that could
  hold the release is final by then.
- **"There is no escrow"** ends a payout for good only when neither the
  finalized nor the confirmed state has the escrow, and the node that says so
  has a clock at or past the earliest refund date. Until then the program closes
  an escrow only once every index is paid, and this payout's isn't. The clock is
  read in the same request as the escrow.

| Code                                         | Retryable | Meaning                                                                                        |
| -------------------------------------------- | --------- | ---------------------------------------------------------------------------------------------- |
| `release_pending_finality`                   | yes       | The bit is set at `confirmed` but not yet at `finalized`.                                      |
| `release_unconfirmed`                        | yes       | Sent, but not confirmed within the bounded wait. The next try looks for it first.              |
| `blockhash_expired`                          | yes       | The transaction can no longer land.                                                            |
| `fee_payer_underfunded`                      | yes       | The fee payer cannot pay fees or rent.                                                         |
| `recipient_account_failed`                   | yes       | The recipient's token account could not be created.                                            |
| `rpc_unavailable`, `rpc_invalid_response`    | yes       | The RPC endpoint failed or answered malformed data.                                            |
| `signer_unavailable`                         | yes       | KMS (or the local signer) could not sign.                                                      |
| `escrow_replaced`                            | yes       | Fewer releases on chain than recorded: a fresh escrow, or a lagging RPC node. Never paid from. |
| `refund_window_reached`                      | no        | `ReleaseWindowClosed`: the refund window opened.                                               |
| `escrow_closed`                              | varies    | The escrow account is gone; retryable until that is certain, and then never tried again.       |
| `escrow_mismatch`, `arbiter_mismatch`        | no        | The escrow is not this pool's or not Verily's arbiter's, or the pool is on another network.    |
| `invalid_recipient`                          | no        | The wallet is not an address, or is the escrow itself.                                         |
| `payout_index_out_of_range`                  | no        | The index is outside the escrow.                                                               |
| `token_account_frozen`                       | no        | The vault or the recipient's token account is frozen (USDC has a freeze authority).            |
| `vault_underfunded`, `token_transfer_failed` | no        | SPL Token refused the transfer.                                                                |
| `release_rejected`                           | varies    | Any other rejection; retryable for transaction-level errors and when no logs say who refused.  |

### When a payout is tried again

The server looks for due payouts every minute (`send_payouts` in
`verily_backend/src/jobs.rs`). A large payout whose reviewer has since lost that
role goes back to the review queue, where another reviewer
[accepts the proof again](verification.md#review-appeals-and-moderation). A try
never holds a database transaction open while Solana answers:

1. It claims the payout: the try is counted, and nobody else may try for ten
   minutes.
2. It settles what the last try sent, for one minute at most. If that one may
   still pay, the try ends here. Otherwise, and unless something holds the
   payout, its status becomes `releasing`.
3. It reads the escrow, stores the signature of the new release and sends it,
   for five minutes at most. If somebody held the payout in the meantime, it
   stores and sends nothing.
4. It stores how that went, but only while the payout is still in that same
   try. A late answer never changes a payout that was released or expired in the
   meantime.

If the server stops halfway, the claim ends after ten minutes. The next try
looks for the last release first, so it finds out whether that one paid.

| Column in `reward_payouts` | Meaning                                                          |
| -------------------------- | ---------------------------------------------------------------- |
| `release_tries`            | How often the payout was tried                                   |
| `release_due_at`           | When it is tried next, or when the claim of the current try ends |
| `last_error_code`          | Why the last try failed; empty during a try and once it has paid |
| `sent_signature`           | The release that was last about to be sent                       |
| `sent_last_valid_height`   | The block height after which that release can no longer land     |

After a failure that can pass by itself (`yes` in the table above), the payout
stays `releasing` and the wait doubles from one minute up to an hour. Any other
failure makes it `failed`. It is still tried once a day, because someone may
have thawed an account or corrected a setting. An escrow that is closed for good
ends the tries, and so does `refund_after`. The winner then sees the reward as
expired. Only a release that was already signed is still looked for after that
date, and until it is settled the reward isn't shown as expired.

The log has a warning for each failed try, and an error (`a payout needs
attention`) for a failure that someone has to repair, or from the sixth try on.
Both name the payout and the code.

### Testing

- Unit tests (`verily_rewards/src/{chain,custody,decide,config,store}.rs`)
  run every method against in-memory gateways and real `pina-rs/solana_kit`
  transaction serialization, with no network. PDA and vault vectors come from
  Agave's Rust derivation.
- The server and the program are tested against the same files, in
  `programs/verily_escrow/tests/mollusk/src`. The `.b64` files hold every
  transaction that the server builds and the Mollusk suite runs, and the escrow
  and vault accounts that the program then writes and the server reads.
  `server_limits.rs` holds the limits of a reward's terms, and `close_rule.rs`
  when the program closes an escrow.
- `devenv shell test:escrow` runs the `verily_escrow` unit tests, builds the
  SBF program (`verily_escrow_sbf`), refreshes the Pina IDL, and runs the
  Mollusk SPL Token integration suite.

### Before devnet and before mainnet

Before devnet:

- Deploy the program with `pina deploy` and record the publication.
- Provision devnet arbiter and fee-payer keys (KMS for any shared
  deployment), fund the fee payer with devnet SOL, and choose an RPC
  provider.
- Have a wallet sign and send the funding, end-early and close transactions,
  through Mobile Wallet Adapter on Android and, for the funding one, the Wallet
  Standard in a browser. Then call `confirmRewardFunding` or `confirmRewardClose`
  until the chain has settled it. The app does this; nobody has yet watched a real
  wallet and cluster go through it.

Before mainnet:

- An external audit of the program, the gateway, and the custody setup.
- Production KMS keys (HSM protection level) provisioned, pinned, and covered
  by IAM that only the server's service account holds; the program's upgrade
  authority held by a reviewed multisig.
- A watcher that records every `EscrowClosed` final bitmap (so payouts can be
  settled after a close the server was not asked for) and compares every
  `PayoutReleased` event with the database by escrow address and index,
  alerting on any release the server did not record.
- Frozen-account handling: USDC's freeze authority can freeze a vault or a
  recipient account. Releases then fail with `token_account_frozen` and need an
  operator flow.
- Priority fees and compute-budget limits for congested slots, RPC redundancy,
  and fee-payer balance monitoring.
- The app asks the wallet for the server's cluster. For now it always names
  `solana:devnet` (`PAYOUT_CHAIN` in `verily_app/src/wallet.rs`): when it links a
  wallet, when it funds, ends or closes an escrow, and in a browser also when it
  looks for the wallets that can link or fund. The sentence above the button that
  funds (`fundingAsks` in `verily_app/l10n/en.arb`) names it too.
- Setting `VERILY_REWARD_MAINNET_ENABLED=true` only after that review.

## Trust and limits

Escrow protects participants from a creator who never pays, and protects
creators from paying more than they budgeted. It does not remove trust in
Verily's verification: the arbiter decides which completions are real. A
compromised arbiter key could release the remaining payouts of open escrows to
accounts it controls. Mitigations:

- The arbiter key lives in Cloud KMS and never exists as bytes on the server.
- Per-escrow exposure is capped by its own budget; there is no shared vault.
- A watcher compares every on-chain `PayoutReleased` event with the database,
  keyed by escrow address and index, and alerts on any release the server did
  not record.

Future work: arbiter rotation, a creator-visible dispute window before large
payouts, Token-2022 support, and native SOL rewards.
