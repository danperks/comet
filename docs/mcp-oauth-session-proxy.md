# Engine proxy for OAuth MCP bearers

Agents never hold the upstream bearer of an OAuth MCP server, or of a network
server whose only secret is its `Authorization` header. They talk to the
engine, and the engine adds the credential it holds at that moment.

## Why

Background renewal (`McpStore::refresh_expiring_oauth`, every 30 s from
`McpStore::register`) refreshes an OAuth credential when less than 20 minutes
remain (or less than half its lifetime, if that is larger). Plain access
tokens last 30 minutes, so Plain is refreshed about every 10 minutes. Before
the proxy, `run_servers` baked `Authorization: Bearer <access token>` into the
descriptor and the agent kept it for its whole session.

On 2026-11-18 a grok chat lost Plain (`Auth required` on
`plain__searchAccounts`) at 19:08Z, 3.5 minutes after Zeron refreshed the
stored Plain token at 19:04:40Z, while the previous access token still had
about 6 minutes of nominal life. Nothing in Zeron revokes an access token on
refresh: `refresh_gated` only posts the refresh grant, and the revocation
endpoint is called only by an explicit sign-out (`revoke_oauth`). So Plain
almost certainly revokes the previous access token when it issues the next
one, and every renewal broke every running session's baked bearer. That is
the working assumption; it was not confirmed against Plain directly, because
a controlled check would spend the live refresh token and rotate the
credential the running engine depends on.

## What ships

- `scope_run` takes the engine's `McpProxyEndpoint` (served IPC port plus the
  agent-scoped token from `{data_dir}/ipc-token-agent`, read by
  `sessions::Inner::mcp_proxy`). For proxied servers (`proxy::proxied`) the
  descriptor keeps its name and transport, its URL becomes
  `http://127.0.0.1:<port>/mcp-proxy/<server-id><upstream path and query>`,
  and its only header is `Authorization: Bearer <agent token>` (plus the
  `X-Agent-Client` chat tag). Local servers, network servers with other
  secret headers, and secretless ones are handed over unchanged.
- The route lives on the IPC listener itself. `zeron_rpc::serve_ipc_listener`
  peeks the first request line; a path the `LocalHttp` handler claims gets
  the connection (hyper HTTP/1.1), everything else goes to the WebSocket
  handshake as before. Every proxied request must present the IPC token
  (`ipc_auth::bearer_scope`, constant time) and carry no `Origin`.
- A request to `/mcp-proxy/<id><rest>` goes to the configured server's origin
  plus `<rest>`, and nowhere else. Hop-by-hop headers, `Host`, the local
  `Authorization`, `Content-Length` and `Accept-Encoding` are dropped; the
  stored headers and current token (`mcp_client::resolved_headers`) are set.
  `Accept`, `Mcp-Session-Id`, `Last-Event-ID` and the rest pass through both
  ways. Redirects are not followed; a same-origin `Location` is rewritten
  under the proxy prefix. `WWW-Authenticate` is not passed back, since the
  agent cannot sign in through the proxy.
- Response bodies stream frame by frame (JSON, streamable-HTTP SSE replies,
  and long-lived SSE streams alike); the upstream connection closes when the
  agent drops its side. For the legacy SSE transport the `endpoint` event is
  rewritten (absolute path or same-origin URL becomes
  `/mcp-proxy/<id>/…`) so the agent posts back through the proxy; relative
  endpoints already resolve correctly. Request bodies are read whole (capped
  at 16 MiB) so a refused request can be replayed.
- On a 401 from an OAuth server the proxy refreshes once through the
  per-server refresh gate (`refresh_rejected`, which skips the grant when a
  concurrent refresh already replaced the rejected token) and retries the
  request: a 401 is a refusal before any work, so replay is safe for every
  method. `invalid_grant` forgets the credential and marks the server
  needs-auth once (`reauth_required_once`), and the proxy answers 401
  `needs_auth`; later requests are answered 401 locally with no grant
  attempt. A token endpoint that is down backs off as background renewal
  does and the proxy answers 503; the stored refresh token is kept.

## Coverage

- Harnesses: every harness `takes_user_servers` lists gets proxied
  descriptors: the ACP drivers (grok, devin, hermes, pi, antigravity) and
  cursor (its SDK shim maps them to `http`/`sse` entries). Claude Code, Codex
  and opencode read the user's own MCP config and get nothing from Settings →
  MCP, so they are unchanged.
- Devices: a run always executes on the engine hosting the chat, with that
  engine's store and its own loopback port, so a chat hosted on another
  device gets that device's proxy. An engine with no served IPC port (port 0,
  or an unreadable agent token file) falls back to today's direct bearer.
- The agent token travels in the ACP `session/new` / shim stdin JSON, not on
  a command line. It reaches only `agent_allowed` RPC methods and is rotated
  on every engine start, which also ends every run that held it.

Tests: `crates/engine/tests/it/mcp_proxy.rs` runs a fake upstream that
revokes the previous access token on every refresh, covering a session that
outlives a refresh over streamable HTTP (JSON and SSE replies, unbuffered),
`Last-Event-ID`, the legacy SSE transport, session-id round trips, concurrent
401s sharing one refresh, the needs-auth path, and the local credential and
Origin checks.
