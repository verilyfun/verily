# Run Verily from an agent

Verily has an [MCP](https://modelcontextprotocol.io) server. Connect an agent
such as Claude to it and you can create and manage actions without opening
Verily. The agent does the preparing. You confirm each change on your phone,
and until you do, nothing about your account changes.

- [Connect an agent](#connect-an-agent)
- [Create an action people are paid for](#create-an-action-people-are-paid-for)
- [What needs your phone](#what-needs-your-phone)
- [Tools](#tools)
- [How a confirmation is checked](#how-a-confirmation-is-checked)
- [Run your own server](#run-your-own-server)
- [Write a client](#write-a-client)

## Connect an agent

Give your agent the app's address followed by `/mcp`. In development that is
`http://localhost:8184/mcp`. For a
[release container](../README.md#production-container) with
`VERILY_AUTH_ORIGIN=https://app.example.com` it is
`https://app.example.com/mcp`.

In [Claude Code](https://code.claude.com/docs/en/mcp), for example:

```sh
claude mcp add --transport http verily https://app.example.com/mcp
```

Your browser opens Verily. Sign in and choose what the agent may do:

| Permission         | The agent can                                          |
| ------------------ | ------------------------------------------------------ |
| `verily:catalogue` | Browse open actions                                    |
| `verily:progress`  | Also see how your own attempts are going               |
| `verily:create`    | Also read your own actions and prepare changes to them |

Each permission includes the ones above it. None of them lets an agent see
proof, money or your wallet. To disconnect an agent, open
**Settings → Connected agents** in Verily and select **Disconnect**.

## Create an action people are paid for

Tell the agent what you want done, for example:

> Pay people 2.50 to fill a bag of litter on the canal path by Lock 7. Up to
> 20 people, until the end of next month.

1. The agent asks for what is missing: the exact place, how someone proves it,
   how many people can be paid and when it ends. An action doesn't stop by
   itself when its reward does. So the agent closes it at the time the payouts
   end, and after as many completions as there are payouts, unless you want
   people to go on without pay.
2. It writes a draft and calls `check_action`. This runs the same rules as the
   app's own editor and saves nothing, so the agent fixes problems before it
   bothers you.
3. It calls `propose_new_action` and shows you a QR code and a link.
4. Scan the code with **Scan your agent's code** under **Settings** in Verily,
   or with your phone's camera. If the camera opens your browser, select **Open
   the Verily app**. Verily shows the whole action: the place and its exact
   pin, every proof, the reward and the total you would lock up. For an edit
   it also names the draft being replaced.
5. Confirm with your fingerprint, face or passcode, or decline.
6. For a rewarded action, fund the reward from your own wallet. An agent can't
   do this step. Open the draft in a browser that has a Solana wallet, or in
   Verily on an Android phone that has a Solana wallet app. Verily then reads the
   escrow on chain. Ending the reward early and taking back what is left work only
   on Android for now, with the same wallet. See [Reward escrow](reward-escrow.md).
7. Publish the funded action in Verily, or ask the agent to. It calls
   `propose_publish`, and you confirm that on your phone too. Funding alone
   doesn't put it live.
8. The agent calls `get_my_request`, sees what happened and tells you the
   action's link to share.

An action without a reward is published as soon as you confirm it. If it has an
opening time, people can start it from then on.

An agent learns all of this from the server itself. The guide is sent with the
connection, and is also there as the `create_a_rewarded_action` prompt and the
`verily://guide` resource, with a complete example that the tests run.

## What needs your phone

| Change                                         | Who can do it                                                 |
| ---------------------------------------------- | ------------------------------------------------------------- |
| Create an action or a draft                    | The agent prepares it, your phone confirms                    |
| Edit a draft                                   | The agent prepares it, your phone confirms                    |
| Publish a draft                                | The agent prepares it, your phone confirms                    |
| Publish a draft whose reward has ended         | Only you, in Verily, without the reward, unless it has closed |
| Pause or resume an action                      | The agent prepares it, your phone confirms                    |
| Read, check, list, or withdraw its own request | The agent alone                                               |
| Fund a reward                                  | Only you, in Verily on Android or a browser with a wallet     |
| End a reward early, take back what is left     | Only you, in Verily on Android for now, with the same wallet  |
| Link a wallet to be paid                       | Only you, in Verily on Android or a browser with a wallet     |
| Make venue codes, decide appeals               | Only you, in Verily                                           |
| Decide proof that needs a second look          | Verily's reviewers                                            |
| Take part in an action                         | Only you, live on your phone                                  |

A request waits for 24 hours. One agent can have 5 waiting, and all your
agents together can make 20 an hour. If the action changed or its reward ended
after the agent read it, confirming changes nothing and the request is marked
`outdated`. When the reward is why, your phone says so and leads you to the
draft.

You can also find waiting requests under **Settings → Waiting for you**. A
signed-in browser can show or decline one but can't confirm it, so an agent
that controls your browser can't confirm its own request either.

## Tools

| Tool                       | Needs              | What it does                                            |
| -------------------------- | ------------------ | ------------------------------------------------------- |
| `list_open_actions`        | `verily:catalogue` | Lists what people can start: path, proofs, closing time |
| `get_open_action`          | `verily:catalogue` | Reads one open action                                   |
| `list_my_attempt_statuses` | `verily:progress`  | Lists your own recent attempts and their status         |
| `list_templates`           | `verily:create`    | Lists ready-made drafts to start from                   |
| `list_my_actions`          | `verily:create`    | Lists your actions and where each one stands            |
| `get_my_action`            | `verily:create`    | Reads one of your actions, its state and its revision   |
| `check_action`             | `verily:create`    | Checks a new action and says what to fix. Saves nothing |
| `propose_new_action`       | `verily:create`    | Asks you to confirm a new action                        |
| `propose_draft_edit`       | `verily:create`    | Asks you to confirm an edit to a draft                  |
| `propose_publish`          | `verily:create`    | Asks you to confirm publishing a draft                  |
| `propose_pause`            | `verily:create`    | Asks you to confirm pausing or resuming                 |
| `list_my_requests`         | `verily:create`    | Lists what this agent asked you to confirm              |
| `get_my_request`           | `verily:create`    | Reads one request and its outcome                       |
| `withdraw_my_request`      | `verily:create`    | Takes back a request that is still waiting              |

For your own actions, `state` says where each one stands:

| `state`               | Meaning                                                     |
| --------------------- | ----------------------------------------------------------- |
| `draft`               | Not published                                               |
| `draft_needs_funding` | Not published, and you have to fund its reward first        |
| `not_yet_open`        | Published, but its opening date is still ahead              |
| `live`                | Published and open. This is the only state people can start |
| `app_unavailable`     | Its App is off or can't confirm it, so nobody can start it  |
| `paused`              | You paused it, and you can resume it                        |
| `closed`              | Its closing date has passed. It can't open again            |
| `full`                | It has every completion it takes. It can't open again       |
| `completed`           | It's finished                                               |
| `held`                | Hidden for safety. Only you see it, and its page says why   |

`list_open_actions` leaves out what people can't start, and `get_open_action`
refuses it. Verily's own list and pages use the same rule.

A refusal says what to change, such as "title must have 1 to 128 characters".
Text written by other people is checked for prompt injection before an agent
sees it. When it doesn't pass, `get_open_action` sets `text_withheld` and
returns only the facts. Text that agents send is checked the same way before it
is stored.

From `verily:progress` up, `get_open_action` also says how often you have won an
action's reward and how often you can. An agent that may only browse isn't told.

## How a confirmation is checked

The server issues a fresh challenge when you open a request on your phone. It
is valid for ten minutes, works once, and is never in anything an agent
receives. The phone signs the challenge together with the exact text of the
change it showed you, so a signature can't be moved to another request or to
different words.

- An iPhone signs with the
  [App Attest](https://developer.apple.com/documentation/devicecheck/establishing-your-app-s-integrity)
  key registered to your account.
- An Android phone makes a new hardware key for each confirmation. Its
  [attestation](https://developer.android.com/privacy-and-security/security-key-attestation)
  must come from a locked, verified phone running Verily's own release build,
  and a [Play Integrity](https://developer.android.com/google/play/integrity)
  verdict is required too where the server has it set up.

An iPhone key belongs to one account. An Android key is new each time, so on
Android any phone that passes these checks and is signed in to your account can
confirm, not only one you have used before.

These are the same checks that guard [captured proof](verification.md). The
app asks for your fingerprint, face or passcode before it signs. That prompt is
enforced by the app, not by the signing key. It needs a screen lock, and
Android 11 or later.

This protects against an agent acting alone. It does not stop someone who holds
your unlocked phone and knows its passcode, and it covers what agents do over
MCP. Creating an action yourself in the web app, or with a
partner API key, works as before.

## Run your own server

Confirmations need the phone checks to be configured. Without them the server
still takes requests from agents but refuses every confirmation, in development
too. [Verification](verification.md) lists the settings for App Attest, Android
key attestation and Play Integrity.

`[mcp]` in [`leptoskit.toml`](../leptoskit.toml) turns the server on. It limits
each connection to 60 requests a minute and each request to 64 KiB.

## Write a client

Use a Streamable HTTP client with OAuth discovery, dynamic registration and
S256 PKCE. The issuer is the app's canonical origin, such as
`https://app.example.com`. Use the same origin throughout the flow, including
the port. A desktop or server client can send requests without a browser Origin
header. Direct browser calls are same-origin by default.

1. POST to `/mcp`. The 401 challenge points to
   `/.well-known/oauth-protected-resource/mcp`. Check its resource and issuer,
   then read `/.well-known/oauth-authorization-server` on that issuer.
2. POST JSON to `/oauth/register` with your own HTTPS callback. For example,
   `{"client_name":"My agent","redirect_uris":["https://client.example/callback"],"token_endpoint_auth_method":"none","scope":"verily:catalogue verily:progress verily:create"}`.
   Use the returned `client_id`. Keep the registration management token private.
   The name you register is the one people see when they confirm.
3. Open `/oauth/authorize` in the browser. URL-encode `response_type=code`,
   the client ID and exact redirect URI, a fresh random `state`, a fresh
   PKCE `code_challenge` and `code_challenge_method=S256`, `scope`, and
   `resource` set to the full MCP URL. Sign in and review access at
   `/consent`. Use `prompt=consent` to review a previous grant again.
4. Check the callback's `state` and `iss`. Stop on `error`. Exchange the
   code at `/oauth/token` as a form with `grant_type=authorization_code`,
   `client_id`, `redirect_uri`, `code`, `code_verifier` and the same `resource`.
   Use the granted scope from the response. Send the access token only as
   `Authorization: Bearer …` to that MCP URL. To renew, POST a form to
   `/oauth/token` with `grant_type=refresh_token`, `client_id`, the latest
   `refresh_token` and the same `resource`. Replace the previous token pair.
5. Call `tools/list`, then `tools/call`. To revoke the token, POST a form with
   `client_id` and `token` to `/oauth/revoke`.

Leaving scope out during registration or authorization gives
`verily:catalogue` only. Ask for every permission your client can use: the
person picks which to allow, and may allow fewer. `list_open_actions` returns
up to 20 of the newest actions that people can start, and
`list_my_attempt_statuses` up to 20 of your latest 100 attempts. Resolve paths
on the app origin and open them in Verily without forwarding the token.

A propose tool returns the request as structured content, plus the QR code
twice: as a PNG image, and as text for a terminal. Show either one, or the
`confirm_url`. Then wait for the person instead of polling. `get_my_request`
once every 30 seconds is plenty.
