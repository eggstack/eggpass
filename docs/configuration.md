# Configuration

## Config file and data directory

The default config is `~/.config/eggpass/config.toml`. On first run, eggpass
writes a file with the defaults. A missing config uses defaults; a command that
loads invalid TOML or an invalid value fails. Use `eggpass edit` to edit and
validate it. The `--config <PATH>` option changes only the config file path,
not the credential, key, PID, or log locations.

The data directory is selected in this order:

1. `EGGPASS_HOME`, which relocates all eggpass files.
2. `XDG_CONFIG_HOME/eggpass`.
3. `~/.config/eggpass`.

## Core settings

This valid example shows the main settings and defaults. Omitted OAuth
settings use built-in provider values.

```toml
host = "127.0.0.1"
port = 8484
api_key = ""
log_level = "info"
allow_privileged_port = false

[timeouts]
connect_seconds = 30
global_seconds = 1800
body_seconds = 1800

[server]
max_connections = 256
max_body_bytes = 33554432
idle_timeout_seconds = 120
write_timeout_seconds = 600
head_timeout_seconds = 60
body_stall_timeout_seconds = 120

[update]
repository = "eggstack/eggpass"
manifest_name = "release-manifest.json"

[providers.xai]
enabled = true
upstream = "api"

[providers.openai]
enabled = true

[routing]
default_provider = "xai"

[routing.prefixes]
"grok-" = "xai"
"gpt-" = "openai"
"codex" = "openai"
```

| Setting | Default | Meaning |
| --- | --- | --- |
| `host` | `127.0.0.1` | Listen address. Use `eggpass host` to change it. |
| `port` | `8484` | Listen port. Use `eggpass port` to change it. |
| `api_key` | empty | Optional static client key, accepted alongside keys from `eggpass key add`. One key source is required to start the server. |
| `log_level` | `info` | `error`, `warn`, `info`, or `debug`. |
| `allow_privileged_port` | `false` | Must be `true` to use a port below 1024. |
| `timeouts.*` | See example | Upstream connection, whole-request, and response-body limits in seconds. |
| `server.*` | See example | Local connection limit, idle and write timeouts, and request read deadlines. |
| `server.max_body_bytes` | `33554432` | Largest request body in bytes, including inline base64 media. Clamped to 1 through 256 MiB; a larger body answers `413 body_too_large`. |
| `server.head_timeout_seconds` | `60` | Budget for the whole request head, counted from its first byte. A head that misses it is closed without a response. Clamped to at least 1. |
| `server.body_stall_timeout_seconds` | `120` | How long a body read may make no progress before the connection closes. Any arriving data resets it, so a slow upload still finishes. Clamped to at least 1. |
| `providers.*.enabled` | `true` | Disable a provider without deleting its credentials. Routing to a disabled provider does not serve requests. |
| `providers.xai.upstream` | `api` | `api` uses `https://api.x.ai/v1`; `build` uses `https://cli-chat-proxy.grok.com/v1`. |
| `routing.default_provider` | `xai` | Provider used when no model prefix matches. |
| `routing.prefixes` | See example | Model-name prefixes mapped to providers. |
| `update.*` | See example | Repository and release-manifest name used by `eggpass update`. |

For a prefix match, the longest matching prefix wins. With the defaults, names
beginning with `grok-` route to xAI; names beginning with `gpt-` or `codex`
route to ChatGPT. Unmatched names route to xAI. Routing uses the model name,
not the endpoint path.

The advanced `[oauth.xai]` settings are `client_id`, `issuer`, `scopes`, and
`referrer`. `[oauth.openai]` supports `issuer`, `scopes`, `agent_name_hint`,
`resource`, and `ext_agent_host_id`. `scopes` can be a space-separated string
or an array of strings. Leave these at their built-in values unless a provider
requires a change. The ChatGPT host ID is generated and recorded on first
sign-in if it is absent.

## EggPool

`eggpass eggpool --control HOST:PORT --server-name NAME --ca PATH [--label NAME]`
enables the optional outbound EggPool reverse tunnel. `control` must be a bare
Eggress control host and TCP port, not a URL. `server-name` is the TLS name
checked for the control server, and `ca` is a path to its CA PEM bundle.

EggPool mode refuses to start unless `host` is loopback. EggPass uses a fixed
loopback forwarding target equal to its configured listener address, so ticket
data cannot select an arbitrary target. EggPool must rewrite forwarded HTTP
`Host` headers to `127.0.0.1` (or `localhost`) to pass the loopback authority
guard.

The config stores only non-secret fields: `enabled`, `control`, `server_name`,
`ca`, and an optional `label`. Enrollment tokens, client certificates and
private keys, and status state live in owner-only files in the data directory.
The one-line ticket printed by setup is a bearer secret. See
[eggpool.md](eggpool.md) for the wire contract, and use
`eggpass eggpool --revoke` to remove local state and disable the tunnel.

## Keys and network exposure

A client key is required to start the server, including on loopback. Use
`eggpass key add` to create a numbered, revocable key, or set `api_key` for one
static key. The static key is readable in the config; issued keys are shown
once and stored as salted hashes. Clients may send either as
`Authorization: Bearer <key>` or `X-Api-Key: <key>`.

The server listens on loopback by default. Binding to a non-loopback address
exposes the proxy and the provider accounts it can use, so a key is required
for that bind. `GET /health` and `GET /v1/last-inference` are unauthenticated
probes: health returns JSON with `status`, `service`, and a version string,
and last-inference returns only per-provider client-facing HTTP status codes.

`GET /v1/usage` is not an unauthenticated probe. It accepts a regular client
key with normal access, or the daemon's separate runtime usage credential for
a bodyless `GET /v1/usage` only. That credential is generated for each daemon
start, stored as `usage.key`, and removed on graceful shutdown if it still
matches. It is not a regular client key. The endpoint returns quota data for
enabled providers, so protect the server before exposing it.

Inference requests, including prompts and request content, are sent to the
provider selected by routing and do not stay on this machine. `eggpass status`
may contact providers to count available models. For the usage cache and
fallback rules, see [commands.md](commands.md#usage).

Use `eggpass host` and `eggpass port` to change a live server's address. These
commands update the config and restart the server when needed. Manual config
edits take effect when the server next starts.

## Files

| Path | Contents and handling |
| --- | --- |
| `config.toml` | Settings, possibly including the readable `api_key`. Created with mode `0600`. |
| `keys.json` | Issued-key numbers, labels, visible prefixes, salts, and hashes. Never full keys. Mode `0600`. |
| `usage.key` | Per-daemon runtime bearer credential restricted to bodyless `GET /v1/usage`. Replaced at startup and removed on graceful shutdown when it still matches. Mode `0600` on Unix; current-user-only ACL on Windows. |
| `credentials/xai.json` | xAI OAuth credentials, including tokens. Mode `0600`. |
| `credentials/openai.json` | ChatGPT OAuth credentials, including tokens. Mode `0600`. |
| `eggpass.pid` | Daemon process ID and the address and port it serves. |
| `eggpass.log` | Daemon log. |

The data and `credentials` directories use mode `0700`; credential and key
files use `0600` on Unix. On Windows, daemon startup applies protected
current-user-only ACLs to the data directory and `usage.key`, and fails closed
if that protection cannot be established. A crash or forced termination may
leave a stale `usage.key`; the next daemon start replaces it before serving.
Keep any custom config file that contains `api_key` private too.

With the default data directory, xAI credentials may be read from
`~/.grok/auth.json` when `credentials/xai.json` is absent. If an imported
refresh token is rotated, eggpass stores its replacement in its own credential
file and leaves the Grok CLI file untouched. `EGGPASS_HOME` disables this
import to keep a relocated installation isolated.

Installations from before the rename may have data in `~/.config/grokproxy`.
On first run, eggpass copies the old data into the new directory and leaves the
original in place.
