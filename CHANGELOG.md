# Changelog

Notable changes to eggpass are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.4] - 2026-11-30

### Added

- Carry non-text content through ChatGPT's Chat Completions translation:
  `image_url` becomes `input_image` with `detail` preserved, and `input_audio`
  and file parts are mapped to their Responses equivalents. An image-only
  message no longer disappears.
- Return a refusal as a non-text `content` part, in both non-streaming and
  streaming answers, instead of an empty answer.
- Carry request fields with a mechanical Responses equivalent, including
  `response_format` to `text.format`, and pass Responses-native tools through.
- Add an optional `server.max_body_bytes` setting, defaulting to 32 MiB.
- Add `server.head_timeout_seconds` and `server.body_stall_timeout_seconds`,
  defaulting to 60 and 120 seconds, so a request that stalls part-way through
  its head or body is closed.
- Add probe-gated routing for native media endpoints. A route is enabled only
  after `eggpass probe media` records a provider-side success for it, so an
  unprobed path still answers `404`.
- Add `eggpass probe media`, which asks a provider directly whether its
  subscription serves a media endpoint and reports the status, origin, content
  type, byte count, and any `error.type` and `error.code`, without printing,
  storing, or forwarding the response body.
- Enable `POST /v1/images/generations` for the x.ai provider, after
  `eggpass probe media` recorded a `200 application/json` answer from
  `https://api.x.ai` on 2026-11-28. ChatGPT's candidate stays disabled: its
  subscription token is refused at the OAuth boundary with `401`, so that
  endpoint was never exercised and its support is unmeasured. Send `model`,
  `prompt`, and `n` to the x.ai route; an OpenAI-shaped `size` is refused
  with `400`.

### Changed

- Clarify that translated inputs the ChatGPT translator cannot represent
  (including unsupported content parts and image/audio generation tools) get
  named `400` errors, while provider policy separately strips exactly these
  14 fields before forwarding: `background`, `conversation`, `max_tool_calls`,
  `metadata`, `moderation`, `multi_agent`, `prompt`, `prompt_cache_retention`,
  `safety_identifier`, `temperature`, `top_logprobs`, `top_p`, `truncation`,
  `user`.
- Answer a chat or Responses request without a readable `model` with
  `400 missing_model` instead of routing it to the default provider.
- Split `EDITOR` and `VISUAL` into a program and its arguments, so values such
  as `code --wait` and `vim -f` launch the editor that was named.
- Resolve one `eggfetch-core` 0.4.1 across the CLI, `eggpass-auth` and the
  Python bindings instead of mixing the lines the updater pulls in.

### Fixed

- Show x.ai product usage as shares of the same weekly pool under one meter,
  not as separate `% left` bars that read as independent allowances.
- Fail an answer or stream whose content cannot be expressed in the Chat
  Completions shape with `unmappable_output_item` instead of empty content.
- Name the limit and the inline-media cause in the `413` response.
- Refuse a request whose body framing is ambiguous instead of guessing. An
  unparseable `Content-Length` used to mean "no body", so its bytes were read
  as the next request line and could carry a second request past the gate.
- Close a request that stalls part-way through its head or body. The idle
  timeout reset on every read, so a peer sending one byte at a time was never
  closed: the head now has one absolute budget measured from its first byte,
  and a body has a no-progress budget that leaves a slow upload alone.
- Grow a body buffer with the bytes that arrive rather than reserving the
  announced length before any of it has been sent, and reject a body that
  ends early instead of accepting a truncated one.

### Security

- Pin every third-party action in the three publish workflows to the commit
  its tag pointed at, so a moved tag cannot change what a release runs.

### Notes

- The server has no unauthenticated state. With neither an issued key nor a
  config `api_key` it refuses every request with `401 no_api_key`, and the
  documentation now says so instead of describing an open loopback endpoint.

## [0.1.3] - 2026-11-22

### Added

- Add the independently versioned async `eggpass-auth` Rust library and its
  Python `asyncio` bindings.
- Allow users to paste the full OAuth callback URL into the waiting CLI when
  the browser cannot reach the loopback listener.

### Changed

- Show available usage reset times and countdowns inline in the human-readable
  `eggpass usage` report.

## [0.1.2] - 2026-11-20

### Added

- Add an authenticated `GET /v1/usage` endpoint with an in-memory report
  cache and bounded, demand-triggered refresh.
- Make `eggpass usage` reuse the daemon's cached report when available, while
  retaining guarded direct-collection fallback.
- Add optional usage reporting from the local Codex app-server for the enabled
  OpenAI provider; this may describe a separate account.

### Security

- Generate a daemon runtime credential for the usage endpoint, separate from
  regular client keys and restricted to bodyless `GET /v1/usage`.

## [0.1.1] - 2026-11-16

### Added

- Add Windows MSVC support to daemon process handling and release builds.

### Fixed

- Make HTTP test servers reliable on Windows by reading complete requests and
  joining their server threads.

## [0.1.0] - 2026-11-14

First release of the local OpenAI-compatible proxy for Grok and ChatGPT.

### Added

- OpenAI-compatible endpoints for Chat Completions, the Responses API, and
  model discovery. Chat Completions can stream incrementally.
- OAuth sign-in for x.ai and ChatGPT. x.ai supports device-code sign-in for
  headless use; ChatGPT uses Sign in with ChatGPT for Open Source.
- Model-based provider routing, live model catalogues, and Chat Completions
  translation for ChatGPT.
- Client-key creation, listing, and revocation. Issued keys are shown once and
  stored as salted hashes.
- Daemon commands, address changes with rollback, and `croncheck` for scheduled
  startup.
- `eggpass update` for checksum-checked installation of published releases.
- `eggpass usage` reads provider usage on demand. xAI usage is available where
  the account exposes it. ChatGPT usage is reported as unavailable because
  Sign in with ChatGPT does not provide a quota API. When the daemon has served
  an inference, the report can also show its latest client-facing HTTP status
  for each provider. This status is held in memory only; prompts and responses
  are not stored as history.
- `GET /v1/last-inference` returns only the latest client-facing status code
  for each provider. It does not require a client key. The authority check
  still applies on loopback.

### Fixed

- ChatGPT reasoning levels and output-token limits are translated to the
  Responses API fields it accepts.
- ChatGPT tool calls are translated to the Chat Completions format and carried
  back with tool results.
- Provider model errors retain their useful status and error code.
- Streaming preserves multi-byte characters split across socket reads, both
  for translated SSE and responses aggregated for non-streaming clients.
- Known endpoints return `405 Method Not Allowed` with an `Allow` header when
  called with the wrong method. Unknown paths still return `404`.
- Oversized or malformed chunked request lines are rejected without aborting
  the daemon. Authentication is checked before request bodies are retained,
  and health-check bodies are discarded.
- An OAuth callback with the wrong state no longer cancels an active login.
- Device-flow verification URLs are checked using browser-compatible URL
  parsing and exact trusted-host matching.
- Revoking the last issued key reports that protected requests will be refused
  until a key is added again.

### Security

- A client key is required to start the server. Protected API routes require a
  valid key. `/health` and `/v1/last-inference` remain unauthenticated.
- On loopback, requests with an unrecognized `Host` header are refused with
  `421 Misdirected Request`.
- The log redactor removes bare `?key=` values without matching names such as
  `monkey=`.
- Client credentials are removed before requests are forwarded. OAuth tokens
  are sent to their respective providers over HTTPS and are not returned to
  clients or written to logs.
- OAuth credentials and issued-key hashes are stored in restricted files.
- The server refuses to bind outside loopback without a client key.
- Config files are written with mode `0600`. A key store that becomes
  unreadable is reported in the log rather than silently failing open.
- `EGGPASS_HOME` no longer imports credentials from `~/.grok/auth.json`.

### Notes

- The project was renamed from `grokproxy` to `eggpass`. Existing data is
  copied to `~/.config/eggpass`; the old directory is left in place.

[Unreleased]: https://github.com/eggstack/eggpass/compare/v0.1.4...HEAD
[0.1.4]: https://github.com/eggstack/eggpass/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/eggstack/eggpass/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/eggstack/eggpass/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/eggstack/eggpass/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/eggstack/eggpass/releases/tag/v0.1.0
