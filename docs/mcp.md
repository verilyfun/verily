# Connect a client to Verily

Use a Streamable HTTP client with OAuth discovery, dynamic registration and
S256 PKCE. Enter the app's canonical origin followed by `/mcp`, for example
`http://localhost:8184/mcp` in development. For a
[release container](../README.md#production-container) with
`VERILY_AUTH_ORIGIN=https://app.example.com`, connect to
`https://app.example.com/mcp`. The issuer is `https://app.example.com`.
Use the same origin throughout the flow, including the port. A desktop or
server client can send requests without a browser Origin header. Direct
browser calls are same-origin by default.

Agents have read-only access and cannot see proof. To withdraw a grant,
open **Settings → Connected agents** in Verily and select **Disconnect**
next to the agent's name.

1. POST to `/mcp`. The 401 challenge points to
   `/.well-known/oauth-protected-resource/mcp`. Check its resource and issuer,
   then read `/.well-known/oauth-authorization-server` on that issuer.
2. POST JSON to `/oauth/register` with your own HTTPS callback. For example,
   `{"client_name":"My reader","redirect_uris":["https://client.example/callback"],"token_endpoint_auth_method":"none","scope":"verily:catalogue"}`.
   Use the returned `client_id`. Keep the registration management token private.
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
5. Call `tools/list`, then `tools/call` with the tool name and empty
   `arguments` object. Each grant allows 60 requests per minute. To revoke
   the token, POST a form with `client_id` and `token` to `/oauth/revoke`.

Omitting scope during registration or direct MCP authorization defaults to
`verily:catalogue`. This grants `list_open_actions`, which returns action
paths, proof types and closing times. To offer progress as an optional extra,
register and request `verily:catalogue verily:progress`. Approving
`verily:progress` includes catalogue access and adds `list_my_attempt_statuses`
for the signed-in person's own action paths and statuses. Each tool returns
up to 20 results from the latest 100 candidates. Resolve paths on the app
origin and open them in Verily without forwarding the token.
