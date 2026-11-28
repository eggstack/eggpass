# How it works

`eggpass` runs an OpenAI-compatible HTTP API on your machine. It authenticates
to x.ai or OpenAI with your subscription credentials, then forwards inference
requests to that provider.

```text
client --client key--> eggpass --provider OAuth token--> x.ai or OpenAI
```

Prompts and responses leave your machine and are sent to the selected provider.
`eggpass` does not operate a cloud relay, store prompt or response history, or
log request bodies.

## Request flow

1. The client sends a request to `127.0.0.1:8484` with an `eggpass` client key.
2. `eggpass` checks the key and routes by model name. The longest matching
   prefix in `routing.prefixes` wins. Otherwise it uses
   `routing.default_provider`.
3. The proxy refreshes the provider's OAuth token if needed, removes client
   credentials, and forwards the request. While the daemon is running, it starts
   an independent background worker for each enabled provider (xAI/Grok and
   OpenAI/ChatGPT). Each worker checks stored credentials immediately and then
   once a minute, refreshing an access token when it is within five minutes of
   expiry—even when no client traffic arrives.
4. Chat Completions requests for ChatGPT are translated to the Responses API.
   x.ai Chat Completions requests are forwarded in their native format.
5. The provider response is returned to the client. Streaming responses are
   forwarded incrementally.

The Responses API is also available at `POST /v1/responses`.

## Content shapes

What is forwarded, translated, or refused depends on the provider and the
endpoint, not only on the model.

- **x.ai, both endpoints.** The request body is forwarded byte for byte, so
  text, `image_url`, `input_audio`, and file parts reach x.ai exactly as the
  client sent them. The answer is returned unchanged.
- **ChatGPT, `/v1/responses`.** This uses the native Responses shape without
  Chat Completions translation. The provider request policy still applies
  (see the exact stripped-field list below). `input_image` parts and the
  `image_generation` tool already work on this path.
- **ChatGPT, `/v1/chat/completions`.** The request is translated. Text,
  `image_url` (including `detail`), `input_audio`, and file parts are mapped
  to their Responses equivalents. A refusal is returned in `content` as a
  part array; a text-only answer keeps the string form. If the translator
  cannot represent a request part, field, or tool, it returns a named `400`
  before the upstream is called. A Responses output item or part that cannot
  be represented is returned as `unmappable_output_item`, not silently
  dropped. `modalities:["text"]` is omitted as a default no-op. Image/audio
  output requested through `modalities`, Chat `audio` configuration, or
  generation tools is refused by name with `image_requires_responses` or
  `audio_requires_responses` as applicable; use `/v1/responses` instead.

ChatGPT's provider policy removes exactly these top-level request fields
before forwarding, because the live route rejects them if present. The source
comment describes this as 'provider policy from the live route, not an
omission; passing these through makes the upstream reject the whole request.'
This is not a general rule for unsupported inputs: other parameters are
mapped where supported, and fields with no known mapping are rejected by
name rather than silently stripped. The list is defined in
[the provider spec](../src/provider/openai.rs) and covered by
[the `unsupported_fields_are_named_and_provider_rejected_fields_stay_stripped` regression test](../src/server/translate.rs).

<!-- REJECTED_FIELDS:START -->
`background`, `conversation`, `max_tool_calls`, `metadata`, `moderation`, `multi_agent`, `prompt`, `prompt_cache_retention`, `safety_identifier`, `temperature`, `top_logprobs`, `top_p`, `truncation`, `user`
<!-- REJECTED_FIELDS:END -->

Native media endpoints, such as image generation, are declared per provider in
the provider spec. A path is routed only after `eggpass probe media` records a
`2xx` answer with an accepted content type from that provider. x.ai's
`POST /v1/images/generations` meets that bar: `https://api.x.ai` answered
`200 application/json` for `grok-imagine-image-2.0` on 2026-11-28. ChatGPT's
candidate does not, because a ChatGPT subscription token is refused with `401`
at the OAuth boundary, so that endpoint was never exercised and its route stays
`404`, the same as any other unknown endpoint. A request through the proxy
cannot make that measurement, because an undeclared path is refused before any
upstream call is made.

## Sign-in and credentials

Sign-in uses OAuth Authorization Code with PKCE. x.ai supports a device-code
flow for headless machines. ChatGPT uses Sign in with ChatGPT for Open Source.
Each provider has a separate credential file with restricted file permissions.
Tokens are sent only to their respective provider and are not returned to
clients.

Client keys are separate from provider credentials. `eggpass key add` shows a
key once and stores only a salted hash. The key is checked locally on each
request. Add or revoke issued keys without restarting the server. The CLI's
usage request uses a separate private runtime Bearer credential, generated for
each daemon start and accepted only for a bodyless `GET /v1/usage`. It is not
stored in config or the regular key store, cannot authorize inference or other
routes, and cannot satisfy the regular-key startup requirement.

## Model routing and discovery

`GET /v1/models` fetches catalogues from signed-in providers and combines their
usable entries. Provider availability and normalization can affect which
models or fields appear. There is no compiled-in model list. Check the endpoint
for current model IDs.

The model name determines the provider. The default prefix map sends `grok-`
models to x.ai and `gpt-` and `codex` models to ChatGPT. Change the map in
`config.toml` if needed. See [configuration.md](configuration.md#core-settings).

## Authentication and local access

A client key is required to start the server. Configure an issued key or set
`api_key` in `config.toml`. The server requires a valid key on protected routes.
If the last issued key is revoked while the server is running, protected
requests are refused until a key is added.

`GET /health` and `GET /v1/last-inference` do not require a client key. Health
returns the version string. Last-inference returns only the last client-facing
HTTP status for each provider. Both endpoints still use the authority check on
loopback binds.

The server binds to loopback by default. A loopback port can be reached by web
pages, so the client key is required. To connect from another machine, use an
SSH tunnel. If you bind to a non-loopback address, a client key is still
required and the API uses plain HTTP. See [commands.md](commands.md) for the `host` command and remote access guidance.

## Streaming, errors, and usage

Streaming responses are forwarded as chunks arrive. The proxy does not buffer
the full answer before sending it to the client. Provider errors keep their
status codes and error details where supported.

The `eggpass usage` command first requests the running daemon's usage report and reuses its in-memory snapshot when available; the daemon refreshes on demand. A stale last-successful report is shown with a stderr warning. The CLI falls back to direct provider collection when the daemon is stopped or stale, its private runtime usage credential is missing or unreadable, or an older daemon returns `404`; after a transport failure, fallback occurs only if a state recheck confirms the daemon is stopped or stale. Other daemon errors are surfaced. Both paths query only providers enabled in configuration. ChatGPT's OAuth flow has no quota endpoint, so usage is unavailable rather than estimated; when OpenAI is enabled, the optional local Codex app-server may provide a report from a separate account. x.ai's product rows are shares of the same reported pool, printed without bars of their own. The daemon's separate proactive token checks use a four-second OAuth deadline and retry on the next minute if a refresh fails.

The authenticated `GET /v1/usage` endpoint returns the CLI-compatible JSON report. It caches one complete snapshot in memory for 10 minutes, starts at most one demand-triggered refresh, and never polls or writes usage data to disk. Its initiating request waits up to 30 seconds; if that deadline expires it gets `504` while the finite refresh continues. Concurrent requests get `202` with `Retry-After`. A refresh retries only timed-out providers, up to three times at 5/15/30-second intervals. Each xAI billing/settings request is capped at 15 seconds; OAuth refresh has a 60-second total deadline and Codex has an 8-second session deadline. Success adds age and update-time headers; after retry exhaustion, a previous successful snapshot is marked stale during a 10-minute cooldown, or `503` is returned if no good snapshot exists. A daemon restart clears the cache. The latest inference status is read afresh for every report response.

## Updates

`eggpass update` checks the release manifest and downloaded binary before
replacing the executable. It does not restart a running server. Read
[updating.md](updating.md) for the integrity limits and manual restart steps.
