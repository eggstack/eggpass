[![Crates.io version](https://img.shields.io/crates/v/eggpass.svg)](https://crates.io/crates/eggpass)
[![CI](https://github.com/eggstack/eggpass/actions/workflows/ci.yml/badge.svg)](https://github.com/eggstack/eggpass/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://github.com/eggstack/eggpass/blob/main/LICENSE)

# eggpass

A local, OpenAI-compatible proxy for Grok and ChatGPT. Sign in with your
subscription, then point any OpenAI-compatible client at one local API.

`eggpass` runs on your machine and sends inference requests directly to x.ai or
OpenAI. It does not relay through an eggpass service and does not need a
provider API key.

## Requirements

- A sub to grok or chatgpt.
- Rust 1.89 or newer only if you install from source with Cargo.

## Install

Linux and macOS:

```sh
curl -fsSL https://github.com/eggstack/eggpass/releases/latest/download/install.sh | bash
```

Windows, in PowerShell 5.1 or later:

```powershell
$installer = Join-Path $env:TEMP "eggpass-install.ps1"
Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/eggstack/eggpass/releases/latest/download/install.ps1" -OutFile $installer
& $installer
```

To pin an exact release, fetch the script from that release tag and pass the
version:

```sh
curl -fsSL https://github.com/eggstack/eggpass/releases/download/vX.Y.Z/install.sh | bash -s -- --version X.Y.Z
```

```powershell
$installer = Join-Path $env:TEMP "eggpass-install.ps1"
Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/eggstack/eggpass/releases/download/vX.Y.Z/install.ps1" -OutFile $installer
& $installer -Version X.Y.Z
```

The default binary path is
`~/.local/bin` on Unix and `%LOCALAPPDATA%\Eggpass` on Windows. The Bash
installer adds a PATH block to a Bash or Zsh profile when needed; on Windows,
add the directory to `PATH` yourself. Prebuilt installs do not need Rust. The
Bash installer needs `curl` and `sha256sum` or `shasum`.

For a system-wide install, PATH help, and the Cargo fallback rules, see
[Updating](docs/updating.md#installers).

Or use cargo:

```sh
cargo install eggpass
```

To build the current checkout instead:

```sh
cargo install --git https://github.com/eggstack/eggpass
```

## Quick start

```sh
eggpass login              # choose a provider and sign in
eggpass key add laptop     # copy the key, it's only shown once
eggpass run                # start the local server
eggpass status             # check login and server state
eggpass models             # list the models your accounts can use
```

x.ai signs in with a device code by default; `--oauth` uses a browser redirect
and `--device` requests the device flow explicitly. ChatGPT uses a browser
sign-in. Signing in again replaces that provider's saved credential.

`eggpass run` requires a client key. Save the key from `eggpass key add` for your client:

```sh
export EGGPASS_API_KEY='paste-the-key-here'
```

Send a test request, replacing the model with an ID from `eggpass models` or
`GET /v1/models`:

```sh
curl http://127.0.0.1:8484/v1/chat/completions \
  -H "Authorization: Bearer $EGGPASS_API_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"model":"MODEL_ID_FROM_V1_MODELS","messages":[{"role":"user","content":"Hello"}]}'
```

Use `eggpass run --foreground` to keep the server in the current terminal. To
keep it running on Linux, see [`croncheck`](docs/commands.md#croncheck).

## Connect a client

| Setting | Value |
| --- | --- |
| Base URL | `http://127.0.0.1:8484/v1` |
| API key | The key from `eggpass key add`, or `api_key` in the config file |
| Model | An ID returned by `GET /v1/models` |

Send the key as `Authorization: Bearer <key>` or `X-Api-Key: <key>`. A `key`
query parameter is also accepted for clients that cannot set headers, but it
can leak into logs and history, so prefer a header.

Setup examples for the OpenAI SDK, OpenCode, Cline, Continue, and curl are in
[Client setup](docs/client-setup.md).

To use the proxy from another machine, keep it bound to loopback and forward
the port over SSH:

```sh
ssh -L 8484:127.0.0.1:8484 box
```

## Providers and models

Requests route by model name. The longest matching prefix in
`routing.prefixes` wins; unmatched names go to `routing.default_provider`.
With the defaults, `grok-` models go to x.ai and `gpt-` and `codex` models go
to ChatGPT.

`GET /v1/models` merges catalogues from signed-in providers, caching each for
five minutes. A failed refresh keeps that provider's last good list, and a
provider that never answered contributes no models. Normalization can also
hide provider-specific fields, so check the endpoint for current model IDs
rather than relying on a built-in list.

`eggpass` serves Chat Completions and the Responses API. ChatGPT Chat
Completions requests are translated to and from the Responses API. Routing,
translation, and streaming details are in
[How it works](docs/how-it-works.md).

## Keys and local access

The server requires at least one client key: an issued key from `eggpass key
add`, or `api_key` in the config file. Issued keys are shown once and stored
only as salted hashes. Adding or revoking a key takes effect on the next
request without a restart.

The server binds to `127.0.0.1` by default. A loopback port can still be
reached by web pages, so the key is required. `GET /health` and
`GET /v1/last-inference` are unauthenticated: health returns the version, and
last-inference returns only the latest client-facing status per provider.

Prompts and responses are sent to the selected provider. `eggpass` keeps no
prompt or response history.

## Common commands

| Command | Purpose |
| --- | --- |
| `eggpass login` | Sign in to a provider. |
| `eggpass logout` | Revoke and remove a provider credential. |
| `eggpass refresh` | Force-refresh stored credentials without an inference request. |
| `eggpass status` | Show provider login and server state. An expired token is refreshed first. |
| `eggpass models` | List the models the signed-in providers publish. |
| `eggpass usage` | Show subscription usage where available. |
| `eggpass run` | Start the server. Use `--foreground` to keep it in the terminal. |
| `eggpass stop`, `restart` | Stop or restart the server. |
| `eggpass port`, `host` | Show or change the listen address. |
| `eggpass key` | Add, list, or revoke client keys. |
| `eggpass edit` | Edit the config file. |
| `eggpass croncheck` | Start the server if it is not running. |
| `eggpass update` | Install a verified published release. |

See [Commands](docs/commands.md) for flags, exit codes, and side effects.

## Configuration

The config file is `~/.config/eggpass/config.toml`. It is created with defaults
on first run and can be opened with `eggpass edit`.

```toml
host = "127.0.0.1"
port = 8484
api_key = ""
```

See [Configuration](docs/configuration.md) for routing, provider settings,
timeouts, and files on disk.

## Documentation

| Document | Contents |
| --- | --- |
| [Commands](docs/commands.md) | Command syntax, options, exit codes, and effects |
| [Client setup](docs/client-setup.md) | OpenAI SDK, OpenCode, Cline, Continue, and curl |
| [Configuration](docs/configuration.md) | Config settings and files |
| [EggPool](docs/eggpool.md) | Reverse-tunnel enrollment contract and security model |
| [How it works](docs/how-it-works.md) | Routing, translation, authentication, and streaming |
| [Updating](docs/updating.md) | Installers, update verification, and rollback |
| [Troubleshooting](docs/troubleshooting.md) | Common errors and fixes |

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
cargo build --release
```

Tests use a local stub upstream and do not access provider services.

## License

MIT. See [LICENSE](LICENSE).
