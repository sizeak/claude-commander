# MCP: asking Claude about your sessions

Claude Commander can expose its sessions to any [Model Context
Protocol](https://modelcontextprotocol.io) client, so you can ask Claude — in the
app, by voice, or in Claude Code — "does anything need me?" or "what is the login
fix doing?" and get a short spoken-style answer.

It is an extra listener inside the Commander server. It runs only while the server
runs, on its own port, serves nothing but `/mcp`, and has its own bearer token.

## Tools

Every tool is read-only and answers in a few plain sentences (session titles, not
ids), with the details a model needs for a follow-up call alongside as structured
JSON.

| Tool | What it answers |
|---|---|
| `overview` | How many sessions need input, are working, idle or stopped; who needs you; open PRs. Start here. |
| `list_sessions` | One line per session, newest first. Optional `project` filter. |
| `get_session` | One session's state, branch, PR and change summary. |
| `read_session_output` | The last lines of a session's terminal (`lines`: default 20, max 200). |
| `get_session_diff` | A session's diffstat, or with `full = true` the diff itself (truncated past 400 lines). |
| `list_projects` | Projects and their session counts. |

Sessions are named loosely: an exact title or id, an id prefix, a title or branch
with different punctuation ("mcp-server" for "MCP server"), all the words of a
title, or a fuzzy match. A name that fits several sessions gets a "did you mean …?"
answer listing them rather than a guess.

## Enabling it

Add to `config.toml` (see [configuration.md](configuration.md) for its location):

```toml
[mcp]
enabled = true
```

Then run the server: `claude-commander --serve`, `[server] auto_start = true`, or
the standalone `claude-commander-server`. With no server running, nothing listens.
On the first run with `enabled = true` a token is generated and written back as
`[mcp] token`; copy it from the file. Like everything under `[server]`, `[mcp]` is
read once at startup, so changes need a restart.

| Key | Default | |
|---|---|---|
| `enabled` | `false` | Run the MCP listener beside the server. |
| `bind` | `127.0.0.1` | Interface to listen on. |
| `port` | `7880` | Its own port — never the API's. |
| `token` | generated | Bearer token clients must send. Must differ from `[server] token`; the server refuses to start if they match. |
| `allowed_hosts` | `["localhost", "127.0.0.1", "::1"]` | `Host` header values accepted (DNS-rebinding protection). An entry without a port matches any port. An empty list means the loopback default, never "any host". |
| `access` | `"read"` | `"read"` exposes the tools above. `"create"` is reserved for session-creating tools and currently grants the same as `"read"`. |

The settings modal's **Server** tab edits everything except the token.

Builds that don't want MCP at all can drop it (and its `rmcp` dependency) with
the server crate's `mcp` feature: `default-features = false`.

## Claude Code

```sh
claude mcp add --transport http commander http://127.0.0.1:7880/mcp \
  --header "Authorization: Bearer <token>"
```

## Security model

- **Separate token.** The `[server]` token unlocks the whole API — creating
  sessions runs programs on this machine. The MCP token is meant to be handed to a
  third party (a connector, a portal), so it opens only `/mcp`, and the API never
  accepts it.
- **Separate port, one path.** The MCP port serves only `/mcp`; every other path is
  a 401 without the token and a 404 with it. A tunnel routed to it cannot reach
  `/api`, `/ws/attach` or the web UI.
- **Always authenticated.** There is no unauthenticated MCP mode, even on loopback
  and even when the API runs with `--allow-no-auth`.
- **Host allow-list.** Requests whose `Host` is not in `allowed_hosts` are refused
  with 403, which defeats DNS rebinding against a loopback listener.

## Behind a Cloudflare tunnel and MCP portal

The deployment this was built for: Claude (web, mobile, voice) reaches Commander
on a home machine with no inbound ports open, through a Cloudflare MCP portal for
user sign-in and a Cloudflare Tunnel for transport. Hostnames below are
placeholders.

1. **Bind where the tunnel can reach.** If `cloudflared` runs on the same machine,
   the default `127.0.0.1` is fine. If it runs elsewhere on the LAN, set `bind` to
   this machine's LAN address (or `0.0.0.0`).
2. **Route the tunnel to the MCP port.** Add a public hostname, e.g.
   `commander-mcp.example.com`, whose service is `http://<this-machine>:7880` —
   the MCP port, **not** the API's 7878. Routing it to the API would expose the
   full session-control surface.
3. **Allow that hostname.** The tunnel forwards the public hostname as `Host`, so
   add it, keeping the loopback entries for local clients:

   ```toml
   [mcp]
   allowed_hosts = ["localhost", "127.0.0.1", "::1", "commander-mcp.example.com"]
   ```

   Without this every request through the tunnel is a 403.
4. **Protect the hostname with Cloudflare Access** — an Access application on
   `commander-mcp.example.com` whose policy admits only the portal (a service-auth
   policy), so the origin is not reachable by anyone who learns the hostname.
5. **Put an MCP portal in front.** Add `https://commander-mcp.example.com/mcp` as a
   server in a Cloudflare MCP portal, configured to send
   `Authorization: Bearer <[mcp] token>` to it. The portal handles OAuth sign-in
   for Claude and prefixes tool names with the server's name (so `overview`
   appears as something like `commander_overview`).
6. **Connect Claude** to the portal's URL as a custom connector.

Cloudflare's dashboards and APIs change; treat steps 2, 4 and 5 as the shape of
the setup rather than click-by-click instructions, and check Cloudflare's own
documentation for the current way to configure each.

The transport is stateless and answers each request with a single JSON response
(no long-lived event streams), so a proxy's idle-connection timeout does not cut
it off mid-session.

## Troubleshooting

| Symptom | Cause |
|---|---|
| Connection refused | The server isn't running, `[mcp] enabled` is false, or the port differs. The server logs `serving MCP on …` when it starts the listener. |
| 401 | Missing or wrong token — or the `[server]` token was sent instead of `[mcp] token`. |
| 403 "Host header is not allowed" | The request's `Host` (often a tunnel hostname) is not in `allowed_hosts`. |
| Server won't start: "[mcp] token must differ from [server] token" | Set a different `[mcp] token`, or delete it to have one generated. |
