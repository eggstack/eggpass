# Troubleshooting

## Sign-in and keys

**`not logged in` or credentials cannot refresh:** Run `eggpass login` for the
affected provider. Sign-in replaces that provider's saved credential.

**`refusing to run: no client key is configured`:** Add a key with
`eggpass key add`, or set `api_key` in the config file. The client must send
the key with each protected request.

**Proxy returns `401`:** Check `eggpass status`, then compare the client's key
with `eggpass key list` or the configured `api_key`. If the response says no
client key is configured, add one; it takes effect on the next request.

**Browser did not open during sign-in:** Login prints the URL. Open it
manually, or use `eggpass login --provider xai --device` for x.ai device-code
sign-in. If the browser cannot reach the callback listener, copy the whole
callback URL from its address bar and paste it into the waiting terminal;
ChatGPT needs the full URL, not only the authorization code.

**The sign-in page asks for a code:** The command prints the code as
`Your code is: ...`. Open the page the command printed and enter that code
there.

## Server and network

**`421` or a host authority error:** Use `http://127.0.0.1:8484` as the host.
If a reverse proxy is in front, make sure it sends an accepted `Host` header.
Requests addressed to another host are rejected on loopback binds.

**`address already in use` or `port 9000 is taken`:** Another process is using
the port. Choose another with `eggpass port 9001`. The command checks the port
before restarting the server.

**The server runs but does not answer on the configured port:** Run
`eggpass status` to see the host and port it is actually serving. Use
`eggpass port` or `eggpass host` to apply a change.

**A remote client cannot connect:** The server binds to loopback by default.
Use an SSH tunnel, for example `ssh -L 8484:127.0.0.1:8484 box`, instead of
exposing the API directly.

## Requests and models

**Streaming appears buffered:** Test with `curl -N` to disable curl's output
buffering. Provider response time also affects when the first chunk arrives.

**A request returns `model_not_found`:** Fetch `GET /v1/models` with your key
and choose an ID from the response, or run `eggpass models` to see every model
the providers publish. Catalogues are cached in the daemon for five minutes per
provider, so a newly published model can take up to five minutes to appear;
`eggpass models` asks the providers directly. A provider may also omit models
that are unavailable or filtered during normalization.

**A client shows no reasoning levels:** Check whether the model entry in
`GET /v1/models` lists them, and whether the client reads those fields.

**A reasoning level is rejected:** Use a level listed for that model. Providers
can reject levels they do not support.

**`unsupported_content_part`:** A content part or its position cannot be
carried by the ChatGPT Chat Completions translator. Use `text`, `image_url`,
`input_audio`, or a file part with `file_id` or `filename` and `file_data`. A
non-text part in a `system` message or a non-text `tool` output is refused
with a named `400`. This is separate from the ChatGPT provider-policy fields
that are stripped before forwarding, which are listed in
[how it works](how-it-works.md#content-shapes). A native `POST /v1/responses`
avoids Chat Completions projection, but the provider request policy still
applies.

**`unsupported_parameter`:** On translated ChatGPT Chat Completions requests,
the named field has no supported Responses mapping or has an unsupported value.
Examples include `stop`, `seed`, `logit_bias`, `prediction`,
`web_search_options`, `function_call`, `functions`, `n` other than 1,
`logprobs: true`, non-zero penalty fields, and `stream_options` keys other
than `include_usage`. Unknown fields with no mapping are also refused by name.
Remove or correct the field, or use native Responses where appropriate. The
provider-policy list is different: those fields are stripped, not refused.

**`image_requires_responses` or `audio_requires_responses`:** These named
refusals cover output modalities and tools, not only generation tools. An image
modality or image generation tool gets `image_requires_responses`; an audio
modality, Chat `audio` output configuration, or audio tool gets
`audio_requires_responses`. Chat Completions cannot carry these outputs, so
use `POST /v1/responses`. `modalities:["text"]` is omitted as a default
no-op.

**`missing_model`:** The body must be a JSON object with a `model` string. A
non-JSON or model-less body is not forwarded to the default provider.

**`body_too_large` (HTTP 413):** The body exceeds `server.max_body_bytes`
(32 MiB by default). Inline base64 media counts toward the limit. Raise the
setting within its documented range if the request is legitimate.

**`unexpected_media_content_type`:** A native media endpoint answered with a
content type its provider spec does not list. The response is refused rather
than labelled wrongly. Check that the endpoint and the recorded
`eggpass probe media` result agree on the model, origin, and content type.

**`unmappable_output_item`:** The upstream Responses answer contains an output
item, content part, or annotation that Chat Completions cannot express, such as
generated media. A non-streaming call returns HTTP 502 with this code. In a
stream, the named terminal error chunk is emitted only if no answer content has
been emitted yet; once content, a tool call, or a refusal has been emitted,
normal terminal-chunk semantics apply. Retry against `POST /v1/responses`.

**An agent does not run a tool:** Check that the response contains
`message.tool_calls` and that the client handles OpenAI Chat Completions tool
calls. For the tool result, the client must send the assistant's tool call and
the matching `tool_call_id` back in the conversation.

## Usage and updates

**ChatGPT usage is unavailable:** ChatGPT sign-in does not expose a quota API
to eggpass. Use the link shown by `eggpass usage` to view account usage.

**`eggpass update` refuses to replace the binary:** The installation is
Cargo-managed. Run the `cargo install` command printed by the updater instead.

**`eggpass update` says the release is already current:** There is no newer
published release to install.

**The running version is newer than the published release:** The build may be a
local or unreleased version. The updater refuses to downgrade and reports
`refusing to downgrade`. Naming an older version does not change that.

## More help

| Need | Read or run |
| --- | --- |
| Server and login state | `eggpass status` |
| Daemon log | `~/.config/eggpass/eggpass.log` |
| Issued keys | `eggpass key list` |
| Command details | [commands.md](commands.md) |
| Config settings | [configuration.md](configuration.md) |
| Request path and authentication | [how-it-works.md](how-it-works.md) |
