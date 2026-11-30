# Configuration

## Config file and data directory

The default config is `~/.config/eggpass/config.toml`. On first run, eggpass writes a file with the defaults. A missing config uses defaults; commands that load an invalid TOML file or value fail. Use `eggpass edit` to edit and validate it. The `--config <PATH>` option changes only the config file path, not the credential, key, PID, or log locations.

The data directory is selected in this order:

1. `EGGPASS_HOME`, which relocates all eggpass files.
2. `XDG_CONFIG_HOME/eggpass`.
3. `~/.config/eggpass`.

## Core settings

This valid TOML example shows the main settings and defaults. Omitted OAuth settings use built-in provider values.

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
| `api_key` | empty | Optional static client key. It is accepted alongside keys from `eggpass key add`. At least one of these key sources is required to start the server. |
| `log_level` | `info` | `error`, `warn`, `info`, or `debug`. |
| `allow_privileged_port` | `false` | Must be `true` to use a port below 1024. |
| `timeouts.*` | See example | Upstream connection, whole-request, and response-body time limits in seconds. |
| `server.*` | See example | Local connection limit, idle/write timeouts, and request read deadlines. |
| `server.max_body_bytes` | `33554432` | Largest request body in bytes, including inline base64 media. Clamped to 1–256 MiB; a larger body answers `413 body_too_large`. |
| `server.head_timeout_seconds` | `60` | Budget for the whole request head, counted from its first byte. A head that misses it is closed without a response. Clamped to at least 1. |
| `server.body_stall_timeout_seconds` | `120` | How long a body read may make no progress before the connection is closed. Resets with every read that arrives, so a slow upload that keeps sending still finishes. Clamped to at least 1. |
| `providers.*.enabled` | `true` | Disable a provider without deleting its stored credentials. Routing to a disabled provider will not serve requests. |
| `providers.xai.upstream` | `api` | `api` uses `https://api.x.ai/v1`; `build` uses `https://cli-chat-proxy.grok.com/v1`. |
| `routing.default_provider` | `xai` | Provider used when no model prefix matches. |
| `routing.prefixes` | See example | Model-name prefixes mapped to providers. |
| `update.*` | See example | Repository and release-manifest name used by `eggpass update`. |

For a prefix match, the longest matching prefix wins. With the defaults, names beginning with `grok-` route to xAI; names beginning with `gpt-` or `codex` route to ChatGPT. Unmatched names route to xAI. Routing is based on the model name, not the endpoint path.

The advanced `[oauth.xai]` settings are `client_id`, `issuer`, `scopes`, and `referrer`. `[oauth.openai]` supports `issuer`, `scopes`, `agent_name_hint`, `resource`, and `ext_agent_host_id`. `scopes` can be a space-separated string or an array of strings. Leave these at their built-in values unless a provider requires a change. The ChatGPT host ID is generated and recorded on first sign-in if it is absent.

## EggPool

eggpass eggpool --control HOST:PORT --server-name NAME --ca PATH [--label NAME] enables the optional outbound EggPool reverse tunnel. control must be a bare Eggress control host and TCP port (not a URL); server_name is the TLS name checked for the control server; ca is a path to its CA PEM bundle. EggPool mode refuses to start unless host is loopback. EggPass uses a fixed loopback forwarding target equal to its configured listener address; ticket data cannot select an arbitrary target. EggPool must rewrite forwarded HTTP Host headers to 127.0.0.1 (or localhost) to pass the loopback authority guard.

The config stores only non-secret fields (enabled, control, server_name, ca, and optional label). Enrollment tokens, client certificates/private keys, and status state are kept in owner-only files in the data directory. The one-line ticket printed by setup is a bearer secret: give it only to the trusted EggPool enrollment flow. See [eggpool.md](eggpool.md) for the wire contract and certificate exchange. Use eggpass eggpool --revoke to remove local state and disable the tunnel.

## Keys and network exposure

A client key is required to start the server, including when it listens only on loopback. Use `eggpass key add` to create a numbered, revocable key, or set `api_key` for one static key. The static key is readable in the config. Issued keys are shown once and stored as salted hashes. Clients may send either as `Authorization: Bearer <key>` or `X-Api-Key: <key>`.

The server listens on loopback by default. Binding to a non-loopback address exposes the proxy and the provider accounts it can use to the network. A key is required for that bind. The `GET /health` and `GET /v1/last-inference` probes are unauthenticated: health returns a JSON object with `status`, `service`, and a version string; last-inference returns only per-provider client-facing HTTP status codes. `GET /v1/usage` is not an unauthenticated probe. It accepts a regular Eggpass client key with its normal access, or the daemon's separate runtime usage credential as a Bearer token for a bodyless `GET /v1/usage` only. The runtime credential is generated for each daemon start, stored as `usage.key` in the data directory, and removed on graceful shutdown if it still matches; it is not a regular client key. The endpoint returns quota data for enabled providers, so do not expose it without protecting the server.

Eggpass runs locally, but inference requests are sent to the provider selected by routing. Prompts and request content are transmitted to xAI or ChatGPT for inference; they do not stay on this machine. `eggpass usage` prefers the running daemon's cached report and directly collects from providers only when the daemon is stopped or stale, its private usage credential is missing or unreadable, or an older daemon returns `404`. A stale cached report is shown with a warning; other daemon errors are surfaced instead of bypassed. `eggpass status` may contact providers to count available models.

Use `eggpass host` and `eggpass port` to change a live server's address. These commands update the config and restart the server when needed. Manual config edits take effect when the server next starts. See [commands.md](commands.md) for the commands and an SSH tunnel example.

## Files

| Path | Contents and handling |
| --- | --- |
| `config.toml` | Settings, possibly including the readable `api_key`. Normally mode `0600`. |
| `keys.json` | Issued-key numbers, labels, visible prefixes, salts, and hashes. It does not contain the full keys. Mode `0600`. |
| `usage.key` | Per-daemon runtime Bearer credential restricted to bodyless `GET /v1/usage`; replaced at startup and removed on graceful shutdown when it still matches. Mode `0600` on Unix; current-user-only ACL on Windows. |
| `credentials/xai.json` | xAI OAuth credentials, including tokens. Mode `0600`. |
| `credentials/openai.json` | ChatGPT OAuth credentials, including tokens. Mode `0600`. |
| `eggpass.pid` | Daemon process ID and the address and port it serves. |
| `eggpass.log` | Daemon log. |

The data directory and `credentials` directory are restricted to mode `0700`; credential and key files use `0600` on Unix-like systems. On Windows, daemon startup applies protected current-user-only ACLs to the data directory and `usage.key`, and fails closed if that protection cannot be established. A crash or forced termination may leave a stale `usage.key`; the next daemon start replaces it before serving. Keep any custom config file containing `api_key` private too.

With the default data directory, xAI credentials may be read from `~/.grok/auth.json` when `credentials/xai.json` is absent. If an imported refresh token is rotated, eggpass stores its replacement in its own credential file; the Grok CLI's original file is not updated. Setting `EGGPASS_HOME` disables this import to keep the relocated installation isolated.

Installations from before the rename may have data in `~/.config/grokproxy`. On first run, eggpass copies the old data into the new directory and leaves the original in place.
