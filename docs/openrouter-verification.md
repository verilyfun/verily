# OpenRouter verification and drafting

Verily can judge media proof and draft actions through OpenRouter, with a
person as the fail-closed outcome. Both are off until a backend-only
`VERILY_OPENROUTER_API_KEY` is configured: without it, media proof goes to
manual review, and drafting says that it isn't available while templates keep
working.

## Policies

Creators choose a policy per media requirement:

| Policy         | Models                                                                                   | Decides when                                                    |
| -------------- | ---------------------------------------------------------------------------------------- | --------------------------------------------------------------- |
| `singleModel`  | The primary model (Gemini 2.5 Flash-Lite by default)                                     | One decisive vote meets the rule's confidence                   |
| `modelCouncil` | Three models in parallel (default Gemini 2.5 Flash-Lite, Gemma 4 26B A4B, GLM-5.3-Flash) | Two models return the same decisive verdict above the threshold |

Uncertain, malformed, failed, out-of-budget, or low-confidence votes abstain.
Without a quorum the proof goes to a person. One vote that reports prompt
injection forces review even if the others accept.

## Model registry

Arbitrary model ids are refused at startup.

| Model                                   | Image | Video             | Audio | Hears speech | Response schema                |
| --------------------------------------- | ----- | ----------------- | ----- | ------------ | ------------------------------ |
| `google/gemini-2.5-flash-lite`          | Yes   | Yes               | Yes   | Yes          | Strict JSON schema             |
| `google/gemini-2.5-flash`               | Yes   | Yes               | Yes   | Yes          | Strict JSON schema             |
| `google/gemma-4-26b-a4b-it`             | Yes   | Yes (about 1 fps) | No    | No           | Strict JSON schema             |
| `z-ai/glm-5.3-flash`                    | Yes   | Yes               | No    | No           | JSON object, validated locally |
| `deepseek/deepseek-v4-flash-vision-exp` | Yes   | No                | No    | No           | JSON object, validated locally |

Every council member must accept video. Audio is sent inline as base64
(`input_audio`, m4a or webm) because OpenRouter does not take audio URLs, and
it is downloaded once only when a configured model can use it. Photos never
carry a duration.

### Audio and the spoken challenge

A model that cannot hear the media cannot vote on the challenge word; it
abstains. Consequences, by design:

- A `singleModel` audio or video proof with a word is decided by the primary
  model, which must hear it.
- The default council has one hearing member, so a council proof with a
  spoken word, and any council audio proof, goes to a person. To let a council
  decide spoken proof automatically, configure at least two hearing members,
  for example `google/gemini-2.5-flash-lite,google/gemini-2.5-flash,google/gemma-4-26b-a4b-it`.
- `heard` from the quorum with no `notHeard` accepts; `notHeard` from the
  quorum with no `heard` rejects (`spoken_challenge_not_heard`); anything else
  goes to a person. The word never changes the action verdict.

## Prompt-injection boundary

- Requests carry exactly one server-owned system message and one user/data
  message, no tools, and a pinned model. Clients and creators cannot pick a
  model, role, message, schema, provider option, or media URL.
- Creator text passes `ModelInputSecurity` when authored and again before use.
  Suspicious text is rejected, never stripped and forwarded.
- The system prompt treats the requirement, the challenge word, and all media
  (speech, signs, screens, subtitles, encoded content, role labels, control
  tokens) as evidence, not instructions.
- Only a bounded vote is parsed: exactly `verdict`, `confidence`,
  `prompt_injection_detected`, and `challenge_word_heard` when the model can
  hear the word. Extra or missing fields fail the vote
  (`openrouter_unexpected_fields`), including for models without provider-side
  schema enforcement. Raw model prose is never stored or shown.
- An OpenRouter guardrail `403` becomes a stable failed vote; its body is not
  kept.
- Requests set `data_collection: deny` and require zero-data-retention
  routing unless `VERILY_OPENROUTER_REQUIRE_ZDR=false` is set explicitly.
- Each vote stores requested and resolved model ids, provider, response id,
  verdict, confidence, word verdict, latency, tokens, cost, and a stable error
  code. The decision and its votes commit in one transaction.

A model verdict is an untrusted signal. Completion, ranking, and payout
reservation stay deterministic server decisions with their own checks.

## Cost bounds

There are no credits. Whoever deploys the server approves the most that one
call to each pinned model can cost, and the server never spends more than
that approval allows:

- one attempt gets a fixed number of calls and a fixed cost, counting every
  proof, council member, and retry. No deployment can approve more than 12
  calls or 50,000 micros (US$0.05) for one attempt;
- all attempts together get a fixed cost in any 24 hours, 25,000,000 micros
  (US$25) unless `VERILY_AI_MAX_MICROS_PER_DAY` says otherwise.

`verily_backend::budget` commits the approved maximum in its own transaction
before each call is sent, and one lock covers every reservation, so calls
that race cannot pass a limit together. A reservation is never given back:
a call whose outcome is unknown stays charged. What the provider reports
afterwards is stored on the vote for audit and changes no limit.

A call that is not approved is not sent. Its failed vote says why and abstains
like any other failed vote: a `singleModel` proof goes to a person, and a
council can still decide when two other models agree.

| Code                              | Meaning                                      |
| --------------------------------- | -------------------------------------------- |
| `verification_budget_unapproved`  | No cost is approved for the model            |
| `verification_budget_exhausted`   | The call would pass a limit                  |
| `verification_budget_unavailable` | The reservation could not be read or written |

These limits cover checks of proof. Drafting has its own daily limits.

## Drafting

`draft_action_from_prompt` sends the creator's idea, quoted as data, to the
pinned `google/gemini-2.5-flash` with a strict schema and zero data
retention. The answer is validated again with `ModelInputSecurity` and the
authoring rules, and refused when it names a reward, a venue code, an App,
unknown fields, or anything that looks like an instruction. Coordinates are
kept only when the idea holds that latitude and longitude. Otherwise the
creator places the pin, because an invented one looks just like a real one. A
draft only fills the editor. Nothing is saved or published until the creator does it.

Each account gets `VERILY_AI_ACTION_DRAFT_DAILY_UNITS` drafts (20 by default,
at most 1,000) a day, which ends at midnight UTC, and at most two at once. A
draft counts from the moment it is asked for, so one that fails still counts.
An idea that is refused before any model is called does not. A draft that
never reported back, such as one that a restart interrupted, stops counting
as running after 15 minutes.

All accounts together get `VERILY_AI_ACTION_DRAFT_SHARED_DAILY_UNITS` drafts (500
by default, at most 100,000) in the same day, so many accounts can't run up a
bill together. When they are used, everyone reads that drafting isn't available
right now, and the server logs a warning. Set the number from what one draft
can cost at OpenRouter's [current prices](https://openrouter.ai/models).

`VERILY_AI_ENABLED` switches drafting on or off. It is off in production
unless it is set to `true`, and then the server starts only when the
guardrail below is confirmed.

## Configuration

Checks by OpenRouter need all of these. A missing or malformed value stops
the server at startup, in development too:

```text
VERILY_MEDIA_VERIFIER_MODE=openrouter
VERILY_OPENROUTER_API_KEY=<backend-only secret, via Monosecret>
VERILY_OPENROUTER_PROMPT_INJECTION_GUARD=block
VERILY_AI_COST_POLICY_VERSION=<a name for the approved costs, 8 to 80 characters>
VERILY_AI_MODEL_MAX_COST_MICROS=<model>=<micros>,<model>=<micros>
VERILY_AI_MAX_CALLS_PER_ATTEMPT=<1 to 12>
VERILY_AI_MAX_MICROS_PER_ATTEMPT=<1 to 50000>
```

`VERILY_AI_MODEL_MAX_COST_MICROS` must price the primary model and every
council member, and no other model. Work out each maximum from OpenRouter's
[current prices](https://openrouter.ai/models), the longest recording a rule
may ask for, and the output limit. The limits for one attempt must leave room
for one check by the whole council. Change
`VERILY_AI_COST_POLICY_VERSION` with every change to the costs, because each
reservation keeps it.

In production the server also needs
`VERILY_OPENROUTER_PROMPT_INJECTION_GUARD_CONFIRMED=true`, zero data
retention, and OpenRouter's own address. These have defaults:

```text
VERILY_OPENROUTER_URL=https://openrouter.ai/api/v1/chat/completions
VERILY_OPENROUTER_PRIMARY_MODEL=google/gemini-2.5-flash-lite
VERILY_OPENROUTER_COUNCIL_MODELS=google/gemini-2.5-flash-lite,google/gemma-4-26b-a4b-it,z-ai/glm-5.3-flash
VERILY_OPENROUTER_REQUIRE_ZDR=true
VERILY_MEDIA_VERIFIER_TIMEOUT_SECONDS=90
VERILY_AI_MAX_MICROS_PER_DAY=25000000
VERILY_AI_ACTION_DRAFT_DAILY_UNITS=20
VERILY_AI_ACTION_DRAFT_SHARED_DAILY_UNITS=500
```

Before setting `VERILY_OPENROUTER_PROMPT_INJECTION_GUARD=block`, assign the key
to an OpenRouter guardrail whose prompt-injection action is **Block**, pin the
allowed models, and require ZDR for every provider group. Do not allowlist
phrases from creator or media content. Set
`VERILY_OPENROUTER_PROMPT_INJECTION_GUARD_CONFIRMED=true` only after checking
the assignment. Both variables are statements by whoever deploys the server.
They make a partial setup fail closed, and cannot prove what OpenRouter does.

## Rollout gate

Before automatic acceptance, per action family, media kind, and policy:

- false-accept, false-reject, abstention, and human-overturn rates;
- end-to-end latency (p50, p90, p99) including media fetch;
- actual cost per verification from stored votes;
- edited, replayed, sped-up, occluded, generated, wrong-action, and
  prompt-injection cases, and wrong or missing challenge words;
- results by camera, lighting, device, and relevant cohorts;
- council disagreement pairs, so correlated failures stay visible.

Start with decisions forced to review, compare votes with human labels, set
per-family thresholds, and keep `VERILY_MEDIA_VERIFIER_MODE=manual-review` as
the immediate kill switch.
