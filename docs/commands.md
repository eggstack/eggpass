# Commands

`eggpass` runs the proxy on your machine but sends inference requests to the
provider selected by the model route. Prompts are transmitted to xAI or
ChatGPT; they do not stay on the machine. See
[configuration.md](configuration.md) for routing and network settings.

## Start here

A client key is required before the server can start. Create one, sign in to a
provider, then start the server:

```sh
eggpass key add laptop          # copy the key; it is shown only once
eggpass login --provider xai
eggpass run
```

Point an OpenAI-compatible client at `http://127.0.0.1:8484/v1` and send the
key as `Authorization: Bearer <key>` or `X-Api-Key: <key>`. A `key` query
parameter is also accepted for clients that cannot set headers, but it can
leak into logs and history, so prefer a header. The server listens on loopback
by default. See [configuration.md](configuration.md) before binding it to a
network interface.

## Global options

| Option | Meaning |
| --- | --- |
| `--config <PATH>` | Use a different TOML config file for this command. Other eggpass files stay in the usual data directory. |
| `--provider <ID>` | Select `xai` or `openai` for `login`, `logout`, `refresh`, `models`, `usage`, or `probe`. |
| `--verbose`, `-v` | Enable debug logging. |
| `--help`, `-h` | Show help. |
| `--version`, `-V` | Show the version. |

Global options can appear before or after the command:

```sh
eggpass --provider xai login
eggpass --config ./local.toml run
```

## `login` and `logout`

```sh
eggpass login                         # choose a provider interactively
eggpass login --provider xai
eggpass login --provider xai --device  # x.ai device-code flow
eggpass login --provider xai --oauth   # browser flow
eggpass logout                         # choose a signed-in provider
eggpass logout --provider openai
```

Without `--provider`, `login` offers enabled providers and `logout` offers
providers with stored credentials. x.ai uses the device-code flow by default;
ChatGPT uses a browser flow. If the browser cannot reach the callback listener,
copy the whole callback URL from the address bar and paste it into the waiting
CLI. ChatGPT requires the full URL, not only the authorization code.
`--device` and `--oauth` cannot be combined. Signing in again replaces that
provider's stored credentials.

`logout` attempts provider-side revocation, then removes the local credential.
Revocation is best-effort, so a failed revocation does not prevent local
removal. A running server stays up, but requests to the signed-out provider
fail until you sign in again.

**Exit codes:** `login` returns `0` on success or cancellation, `1` on failure,
and `2` if device flow is requested for a provider that does not support it.
`logout` returns `0` on success, cancellation, or failed provider-side
revocation. Credential read or removal errors return `1`.

## `refresh`

```sh
eggpass refresh                         # choose a signed-in provider
eggpass refresh --provider openai       # select one directly
```

`refresh` forces an OAuth credential refresh immediately, even when the access
token is not near expiry. It sends no inference request and keeps the existing
credentials. Without `--provider`, the picker lists providers with stored
credentials; cancelling does nothing. A successful refresh stores rotated
credentials. If the provider rejects the refresh, or the stored credentials
have no refresh token, run `eggpass login --provider <ID>`. If the provider
rotated the credentials but the credential file cannot be written, the command
says the credentials could not be saved and asks for the same sign-in. Those
credentials live only in the command that refreshed them, so they are lost when
it exits and the stored refresh token stays dead. A running daemon that
refreshes the credential itself and cannot write it keeps the new credentials
in memory, so that session keeps working until the next sign-in. The
command returns `1` when an explicitly selected provider cannot be refreshed.
With no selected provider and no stored credentials, it prints `Not logged in.`
and returns `0`.

## `status`

```sh
eggpass status
```

Shows stored account state, the live address and port when the daemon is
running, and the configured authentication state. It may contact signed-in
providers to count available models. It never prints API keys or OAuth tokens.
An expired access token is refreshed at once, so the token line reports the
state that is true now; a refresh that fails says why and points at
`eggpass login`. The refresh is bounded to about ten seconds per provider, so
a refresh that another process is holding is reported rather than waited on.

**Exit code:** `0` if the command completes.

## `models`

```sh
eggpass models                        # every enabled provider you are signed in to
eggpass models --provider xai         # one provider
eggpass models --json                 # the merged OpenAI model list
```

Prints every model the signed-in providers publish, grouped under a provider
heading with a count. A model published by both providers is listed under both,
because the grouped output does not merge them.

```text
x.ai  2 models
MODEL         CTX  EFFORTS
grok-4.7     500k  low..xhigh
grok-4.3       1M  none..xhigh

ChatGPT  2 models
MODEL         CTX  EFFORTS
gpt-6.1-sol  500k  low..ultra
gpt-6-luna   272k  low..max
```

`CTX` is the published context window and `EFFORTS` the reasoning levels the
model accepts. A context size is shortened only when it converts exactly, so
`1000000` prints as `1M` while `131072` stays `131072`. Three or more
consecutive levels print as a range, as in `low..xhigh`; a shorter run, or one
with a gap, stays a list.

Only fields the provider published are shown, so a model with no published
context or effort shows only its id, and no level is ever inferred. Each
provider is asked directly on this run, so a model that was just published
appears without waiting for the daemon or restarting it. The command does not
use the daemon's cache, does not need the daemon to run, and never reads the
usage credential.

`--json` prints the merged `{"object":"list","data":[...]}` document that
`GET /v1/models` returns, pretty printed. As on that route, the first provider
in display order wins a duplicate model ID.

**Exit codes:** `0` if at least one model was printed, `1` if nothing was
printed, either because every signed-in provider failed or because none
published a model, and `2` if no provider is signed in.

## `usage`

```sh
eggpass usage                         # query all enabled providers
eggpass usage --provider xai          # query one provider
eggpass usage --json                  # machine-readable report
```

`eggpass usage` first asks the running daemon for its usage report and reuses
the in-memory snapshot when available. A stale last-successful snapshot is
shown with a warning on stderr. The CLI falls back to direct provider
collection when the daemon is stopped or stale, the private runtime usage
credential is missing or unreadable, or an older daemon returns `404`. After a
connection failure it falls back only if a state recheck confirms the daemon is
stopped or stale. Other daemon errors, rejected credentials, and malformed
reports are surfaced rather than bypassed.

By default the command queries only providers enabled in configuration.
`--provider` selects one enabled provider; selecting a disabled provider, or
running with none enabled, returns an actionable configuration error.

Human-readable output shows the percentage and bar for the allowance left, plus
each available reset time and countdown. JSON preserves the provider-reported
fields. For x.ai, the per-product breakdown is printed as plain rows under a
heading that names the pool it divides, such as
`Usage breakdown (share of the weekly pool)`. Each row is that product's
percentage of the same pool, not a separate allowance with its own remainder.
On the default xAI `api` upstream, the consumer-subscription quota reported
here is separate from inference requests, which are billed to the xAI API
tier. If quota is unavailable, the report may include the latest inference
HTTP status kept by the daemon in memory. That endpoint reports only
per-provider client-facing status codes, never prompts or response bodies.
A provider that did not answer within its deadline appears as failed with the
reason, and the report still succeeds when another provider answered.

**Exit codes:** `0` if at least one provider is signed in and not every
selected provider failed operationally, `1` if every selected provider failed
operationally, `2` if none is signed in.

### Daemon endpoint: GET /v1/usage

The daemon serves `GET /v1/usage` for clients that need the report over HTTP.
A configured or issued client key has its normal full-route access. The CLI's
separate runtime usage credential is accepted only for a bodyless
`GET /v1/usage`; it is not listed with regular keys and cannot start the
daemon. The response body uses the same `{"providers":[...]}` structure as
`eggpass usage --json` and includes only enabled providers. If every provider
is disabled, the endpoint returns a completed empty list. OpenAI/ChatGPT usage
is queried only when that provider is enabled. The optional Codex app-server
result may describe a different account from Eggpass's inference credential.

A complete report stays in daemon memory for 600 seconds from completion. A
cache hit does not contact providers. A cold or expired request starts one
shared refresh, and its initiating client waits at most 30 seconds; after that
it receives `504` while the refresh continues, unless a report was published
in the meantime. Other requests during the refresh receive `202` with
`Retry-After` when no report has been published yet, and the report that
exists with `X-Eggpass-Usage-Stale: true` when one has. Timed-out providers
alone are retried, at most three times after the initial attempt, spaced 5, 15,
and 30 seconds apart. xAI usage requests have 15-second request and body timeouts and
a 5-second connect cap; OAuth refresh has a 60-second total deadline; the
optional local Codex session has an 8-second deadline.

When some providers answer and others do not, the daemon publishes the report
it already has instead of holding the client for the whole retry ladder. The
initiating client receives `200` with the provider that did not answer marked
as failed, and that provider keeps being retried in the background. A partial
report expires after 30 seconds rather than 600, so the provider that did not
answer is asked again once that report is stale. Between two retry rounds the
expired report is served with `X-Eggpass-Usage-Stale: true` instead of being
replaced by a `202`, so a client keeps the report it already has while the
retries continue.

Successful responses include `Cache-Control: private, no-store`,
`X-Eggpass-Usage-Age` in integer seconds, and `X-Eggpass-Usage-Updated-At` in
RFC 3339 UTC. `last_inference` is attached from current daemon state on every
response. If no provider answered at all, the last successful report is
returned with `X-Eggpass-Usage-Stale: true` during a 600-second cooldown; when
no successful report exists, the endpoint returns `503` with `Retry-After`. A
process restart clears the snapshot and cooldown. There is no polling, disk
persistence, or force-refresh operation.

## `probe`

```sh
eggpass probe media --provider xai --model grok-imagine-image-2.0
eggpass probe media --provider openai --model gpt-image-2.5-sunburst --json
```

`eggpass probe media` asks a provider directly whether its subscription serves a
native media endpoint, without going through the proxy. The distinction
matters: the proxy refuses an undeclared media route with its own `404` before
any upstream request, so a request through the daemon measures enablement
rather than the provider. The probe sends one request on the candidate path
(`POST /v1/images/generations` for both providers) using the token already
stored for that provider. No client key is involved, and no response body is
printed, stored, or written to a fixture.

`--model` is required and has no default, because provider slugs change. Take
it from the provider's guide and record it with the result. A slug may contain
only letters, digits, dots, underscores, and hyphens. `--path` is optional and
must match the provider's candidate path. `--body` reads a JSON request object
from a file instead of the provider's minimal body and sets its `model` to
`--model`, so the two cannot disagree. The default bodies differ because the
provider documents differ: x.ai's image guide shows `model` and `prompt` and
answers `400` to an OpenAI-shaped `size`.

The report names the provider, candidate path, method, request model, xAI auth
mode (`api` or `build`, and `null` for OpenAI), origin contacted, HTTP status,
content type, response byte count, whether a `2xx` carried an accepted content
type, the response's `error.type` and `error.code` when the body is JSON, the
UTC date, and the source and scope of the signal. `--json` prints the same
fields as one object.

Read a result literally. A `2xx` with an accepted content type is provider
support for that model on that origin. A `401` or `403` answers a question
about credential custody, not about the path. A `404` names either the model or
the path, so the record must say which was sent. A `2xx` with an unaccepted
content type is a mismatch, not a success.

Stop the daemon with `eggpass stop` first. The probe shares the credential
store with the daemon, and two processes refreshing one token can invalidate
each other's copy. A running daemon produces a warning on stderr, not a
refusal.

**Exit codes:** `0` when a report was produced, whatever status the provider
returned. `1` when the provider is disabled or not signed in, the model, path,
or body is unusable, or the request could not be sent.

## `run`, `stop`, and `restart`

```sh
eggpass run                    # start in the background
eggpass run --foreground       # stay in this terminal
eggpass stop
eggpass restart
```

`run` and `restart` require at least one client key, either from
`eggpass key add` or from `api_key` in the config file. `run` reports when the
daemon is already running. The daemon uses a PID file and a log file; it does
not require launchd or systemd. On Unix, `stop` requests a graceful shutdown
and force-stops the daemon if it does not exit within 10 seconds. On Windows,
`stop` terminates the daemon directly, so in-flight requests may be
interrupted. `restart` checks for a key before stopping the current daemon.

**Exit codes:** `run` and `restart` return `0` when running and `1` on failure.
`stop` returns `0` if stopped or already stopped, and `1` if stopping fails.

## `port` and `host`

```sh
eggpass port                 # show configured address and port
eggpass port 9000            # change the port
eggpass host                 # show the bind address
eggpass host 0.0.0.0         # bind all IPv4 interfaces
```

When the daemon is running, a changed value is applied by restarting it. When
it is stopped, the new value takes effect at the next start. The commands
validate the new address before stopping a running server and roll back the
config if restart fails. A port must be 1 through 65535; ports below 1024
require `allow_privileged_port = true`. Hosts must be IP addresses, or
`localhost`, `local`, or `loopback` for `127.0.0.1`.

Loopback is the safer default. Binding outside loopback exposes the proxy and
the provider accounts it can use, so a client key is required. An SSH tunnel is
an alternative:

```sh
ssh -L 8484:127.0.0.1:8484 box
```

**Exit codes:** `0` if the value is shown or applied, including when already
serving it. `1` for an invalid or unavailable address, a write failure, or a
failed restart.

## `eggpool`

```sh
eggpass eggpool --control pool.example:18443 --server-name pool.example --ca ./eggpool-ca.pem --label workstation
eggpass eggpool --revoke
```

Setup writes non-secret connection settings to `[eggpool]`, creates an EggPass
API key for the agent, and prints one `epagent1.` enrollment ticket to stdout.
Treat the ticket as a secret: it contains the one-time enrollment credential
and the EggPass API key, and is shown only once. If the daemon is running on
loopback, setup restarts it to activate the tunnel; if it is stopped, setup
leaves it stopped. The listener must stay loopback-only while EggPool is
enabled. `eggpass status` reports connection state without printing
credentials.

`--revoke` stops a running daemon before removing local enrollment state and
the EggPool API key. It restarts only if another EggPass API key remains;
otherwise the daemon stays stopped. It does not contact EggPool to revoke a
certificate already issued there, which is a server-side operation. See
[eggpool.md](eggpool.md) for the wire contract.

**Exit code:** `0` on success; `1` if settings, credentials, the CA file, or a
daemon restart cannot be handled.

## `key`

```sh
eggpass key add [LABEL]
eggpass key list
eggpass key revoke <N>
eggpass key revoke --all
```

`eggpass key` with no action lists keys. New keys are shown once; only salted
hashes are stored. Keep the displayed key safe and send it to clients in an
authorization header. Labels are optional. Key numbers are stable and are not
reused. Adding or revoking a key takes effect on the next request without a
restart.

The config file's `api_key`, if set, remains accepted alongside issued keys.
Revoking every issued key does not disable that configured key. With no issued
keys and no configured `api_key`, the running server refuses authenticated API
requests with `401`; `GET /health` and `GET /v1/last-inference` stay open. The
health response is JSON with `status`, `service`, and `version`. The
last-inference response contains only a map of provider names to their latest
client-facing HTTP status codes.

**Exit code:** `0` on success. `1` if the key store cannot be read or written,
or a requested key number does not exist.

## `edit`

```sh
eggpass edit
```

Opens the config in `$EDITOR`, then `$VISUAL`, then `helix`, `vim`, or `nano`,
falling back to `vi`. A value may carry arguments, such as `EDITOR="code -w"`.
They are split from the program and never run through a shell; an unbalanced
quote is reported instead of skipped. The config is validated after the editor
exits.

**Exit code:** `0` if the edited config is valid, `1` if the editor or
validation fails.

## `croncheck`

Start the daemon only if it is not already running. It is intended for a user
crontab, requires a client key, and does not refresh provider tokens itself.
Ordinary success is quiet.

```sh
eggpass croncheck
```

For the standard per-user install at `~/.local/bin/eggpass`, add both lines to
the same user's crontab (`crontab -e`) to start at boot and check every five
minutes:

```cron
@reboot "$HOME/.local/bin/eggpass" croncheck >> "$HOME/.config/eggpass/cron.log" 2>&1
*/5 * * * * "$HOME/.local/bin/eggpass" croncheck >> "$HOME/.config/eggpass/cron.log" 2>&1
```

If the binary is elsewhere, use the absolute path from `command -v eggpass`.
These entries assume the default data directory; if you use `EGGPASS_HOME` or
`XDG_CONFIG_HOME`, set the same value in the crontab. The running daemon, not
`croncheck`, checks enabled xAI/Grok and OpenAI/ChatGPT credentials once a
minute and refreshes tokens within five minutes of expiry. See
[How it works](how-it-works.md).

**Exit codes:** `0` if already running or started, `1` on failure.

## `update`

```sh
eggpass update              # install the latest release
eggpass update 0.1.0        # install an exact version
eggpass update --check      # show what would change
```

The updater uses the published release manifest and checks the downloaded
asset's digest for integrity. The digest does not prove who published it. It
does not restart a running daemon, so that process keeps the old binary until
restarted. Cargo-managed installations cannot be replaced by this updater. See
[updating.md](updating.md) for verification details and installer options.

**Exit codes:** `0` when updated or when `--check` completes, `1` if the
release is unavailable, verification fails, or this installation cannot be
updated.
