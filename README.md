# Peckboard nginx-manager Plugin

Manage an [Nginx Proxy Manager](https://github.com/firestar/nginx-proxy-manager)
instance from Peckboard sessions. NPM ships a built-in MCP server
(`POST <host>:81/api/mcp`, Streamable HTTP, Bearer `npm_…` API keys); this
plugin bridges it into every Peckboard session as MCP tools.

## Tools

| Tool | What it does |
| --- | --- |
| `npm_status` | Configuration + connectivity diagnostics: handshake, server info, negotiated protocol version, and the tool catalog your API key's scopes expose. |
| `npm_list_tools` | The live `npm_*` catalog (proxy hosts, redirection hosts, 404 hosts, streams, certificates, access lists, tags, users, audit log, reports). Compact by default; `names:[…]` returns full input schemas. |
| `npm_call` | Proxy one tool invocation (`tools/call`) to the NPM MCP server, e.g. `{"name":"npm_create_proxy_host","arguments":{…}}`. |
| `npm_configure` | Answers where to configure the connection (Settings); it changes nothing. |

Deliberately a passthrough surface rather than a static mirror of NPM's ~44
tools: the catalog is discovered live, so it always matches your NPM version
and your API key's scopes, and it doesn't bloat every session's tool list.

## Setup

1. In the NPM admin UI create an **API key** (scopes bound what the tools can
   do — e.g. `proxy_hosts:manage`, `certificates:view`).
2. Install this plugin from the Peckboard plugin registry and grant it. It
   requests:
   - `settings` — read its own settings;
   - `secrets` — read the secret `api_key`;
   - `http` — outbound HTTP to **the origin in setting `base_url` only**, with
     LAN and loopback addresses allowed (that is how it reaches a self-hosted
     NPM; untick them at consent if your NPM is public).
3. Configure in Settings → Plugins → nginx-manager → Settings: `base_url`
   (e.g. `http://192.168.1.10:81`) and `api_key` (secret, `npm_…`). Both are
   written only through the admin settings API: the plugin cannot change the
   origin it may reach or its key, so `npm_configure` only points here, and
   Peckboard's `config.json` no longer seeds them.
4. `npm_status` should report `connected: true` and the tool catalog.

## How It Talks to NPM

`src/mcp_client.rs` implements the Streamable HTTP client: `initialize`
(capturing the `Mcp-Session-Id` header) → `notifications/initialized` →
`tools/list` / `tools/call`, parsing both plain-JSON and SSE-framed responses.
The session is cached in the component instance and transparently
re-established when NPM forgets it (it keeps sessions in memory; a restart
drops them) or the settings change. Slow calls are expected — a Let's Encrypt
issuance via `npm_create_certificate` takes tens of seconds — so the manifest
sets `deadline_secs: 120`.

Outbound HTTP goes through Peckboard's `http-request` host function (the
component has no network of its own); the host checks every request against
the granted origin after DNS resolution.

## Build

A WebAssembly component for `wasm32-wasip2`, packed with `manifest.json` by
`peck-plugin` (from the Peckboard plugin SDK):

```bash
./build.sh
# → dist/nginx-manager.wasm
```

Install it from the Plugins screen or the registry. Pushing to
`component-port` or a `v*` tag runs `.github/workflows/release.yml`, which
builds, packs and checks it with the SDK's reusable workflow.

## Tests

- `cargo test` — host-target unit tests (SSE parsing, response decoding,
  endpoint normalisation, the manifest, and the tools against a fake NPM
  endpoint through `peckboard_plugin_sdk::host::mock`, including a denied
  secret read; no network, no wasm).
- `scripts/plugin-smoke/nginx-manager.json` in the Peckboard repository runs
  the packed component in a scratch Peckboard against a fixture NPM MCP
  endpoint on loopback.
