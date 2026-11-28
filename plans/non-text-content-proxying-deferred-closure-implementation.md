# Non-Text Content Proxying — Deferred Closure Implementation Plan

**Status:** Implemented. D1, D2, D3, the default D6 waiver, and D7 are done. D4 ran on 2026-11-28 with explicit approval: `https://api.x.ai` answered `200 application/json` for `grok-imagine-image-2.0`, and the ChatGPT subscription token was refused with `401` at the OAuth boundary before that endpoint was exercised. D5 therefore enabled exactly one route — x.ai's `POST /v1/images/generations` — and left ChatGPT's candidate at `404`, because a `401` answers a question about credential custody, not about the path. The Stage 6 acceptance item in `plans/non-text-content-proxying-implementation.md:192` is now backed by a provider-side result, recorded in `tests/fixtures/media/l1-live-probe-metadata.json`. No credential, prompt, response body, or real user media was written to the repository, and nothing was committed.

**Basis:** Read-only research of the working tree on branch `fix/pypi-classifiers-0.1.1`, HEAD `3cf9fdd` plus the uncommitted corrective and audit-follow-up changes. Provider facts were fetched from the vendor documentation on 2026-11-27 and are cited under "Evidence from provider documentation". Line numbers refer to the current working tree and may move.

## Goal

Close the two deferred items with the smallest honest change set:

1. Replace the circular Stage 6 probe with an instrument that measures the provider, record what it measured, and enable a media route only where a real provider-side signal supports it.
2. Close the Stage 0 genuine-refusal item by recording an explicit documented-schema waiver, or by capturing one benign refusal if that is wanted, and stop describing the fixture set as merely "incomplete".

The load-bearing constraint is that no route is enabled without a provider-side result. Everything else here is in service of making such a result obtainable and interpretable.

## Findings

| # | Severity | Finding | Evidence | Effect |
| --- | --- | --- | --- | --- |
| D1 | Blocker | The Stage 6 gate is circular: the probe measures the proxy's own enablement, not the provider | `scripts/probe-media-endpoints.sh:17,43` posts to `http://127.0.0.1:8787/v1/images/generations`; `src/server/mod.rs:482-488` reaches `media::handle` only in the `NotFound` arm; `src/server/media.rs:20-31` returns `None` when no spec declares the path; both specs ship `media_paths: &[]` (`src/provider/xai.rs:104`, `src/provider/openai.rs:201`) | The proxy answers its generic `404 unknown endpoint` without contacting any upstream, so `ENABLED=no` is guaranteed by construction. The recorded rows in `tests/fixtures/media/l1-live-probe-metadata.json:50-55` carry no provider signal, and the acceptance item at `:192` cannot be closed by running this script. |
| D2 | Blocker | The probe's default models are retired or superseded | `scripts/probe-media-endpoints.sh:19-20` defaults to `grok-2-image` and `gpt-image-1`; OpenAI's deprecations page lists `gpt-image-1` with a 2026-10-23 shutdown; both current guides use other slugs | A model-level rejection would be misread as "the provider does not serve this endpoint". |
| D3 | Major | Auth mode and upstream origin are not recorded, so a non-2xx is unattributable | `src/provider/xai.rs:90` sets `base_url: upstream.origin()`; `src/config.rs:41-45` maps `Api` to `https://api.x.ai` and `Build` to `https://cli-chat-proxy.grok.com` | A Build-mode result describes the Grok CLI proxy, not xAI's public API. The fixture has no field that would reveal which origin was probed. |
| D4 | Major | A provider success can be recorded as `ENABLED=no`, and the discriminating field is discarded | `src/server/media.rs:129-144` turns a 2xx with an unlisted `Content-Type` into `502 unexpected_media_content_type`; the script prints only status and content type and writes the body to `/dev/null` | A proxy-side `502` and a provider-side `401`/`403` are indistinguishable in the recorded output, and the `error.code` that separates them is thrown away. |
| D5 | Major | The documented isolation, "a temporary `EGGPASS_HOME`", cannot authenticate | `plans/non-text-content-proxying-implementation.md:129`; `src/paths.rs:3-7` relocates every file including credentials; `src/paths.rs:150-162` deliberately refuses to import the Grok CLI credential into a relocated installation; the script takes only `EGGPASS_BASE_URL` and `EGGPASS_API_KEY` | A fresh home starts signed out, and signing in there is the provider OAuth flow that is out of scope. The L1 run therefore probed the live daemon with a temporary client key, which is not what the plan describes. |
| D6 | Minor | The genuine-refusal deferral defers a shape that is already documented and pinned | `tests/fixtures/media/responses-refusal.json`, `responses-stream-refusal.txt`; the refusal fields on the Responses streaming-events reference | A live capture would confirm provider behaviour, not an unknown wire shape, so a recorded waiver is a defensible close, and one benign capture closes it more strongly. |
| D7 | Nit | The fixture's `disabled_media_routes` entry reads like a provider result | `tests/fixtures/media/l1-live-probe-metadata.json:50-54` records `provider`, `http_status`, `enabled` | A later reader can cite it as evidence about the provider. It needs a field that says what was measured. |

## Design decision: separate the two questions

Stage 6's exit criterion has always mixed two independent claims:

- **Does our forwarder work?** Already answered offline. Exact-body and content-type forwarding, the `404` for an undeclared path, `405` with `Allow: POST`, `missing_model`, and `unexpected_media_content_type` are pinned at `src/server/tests.rs:1891-2042` and `src/server/media.rs:196-235`.
- **Does the subscription serve the endpoint?** This is the only open question, and it needs a provider-side answer.

The instrument therefore should not travel through the router. A probe that runs in-process against the provider measures the subscription and nothing else, leaves no route reachable, and needs no daemon restart.

Three instruments were considered:

| Option | Cost | Outcome |
| --- | --- | --- |
| Add the candidate to `media_paths` in a throwaway build, restart the daemon, run the current script, revert | Two restarts; the route is live on loopback for the duration; still needs `error.code` to interpret the result | Fallback only. It does exercise the shipped route, but it exposes a route and mixes the two questions again. |
| Copy the credential store into a temporary home and run a second daemon there | A credential copy to a second location, since `EGGPASS_HOME` is the only way a relocated home can authenticate | Rejected: custody exposure for a one-off measurement. |
| **An in-process `eggpass probe media` subcommand** | New additive CLI surface, one module; no route, no restart, no credential copy | **Chosen.** The repository already makes authenticated upstream calls from the CLI outside the daemon (`src/provider/usage/xai.rs:70-76,198-204`), so both the pattern and the token reuse exist. |

## Stages

### Stage D1 — Correct the record before adding machinery

No behavior change. Every item is a claim a reader could otherwise act on incorrectly.

- In `plans/non-text-content-proxying-implementation.md`:
  - `:3` — replace the sentence that says local proxy checks returned `404` with `ENABLED=no` for both media candidates with one stating that the check measured proxy enablement and could not measure provider support, because a disabled candidate is refused before any upstream call.
  - `:129` — replace the `temporary EGGPASS_HOME` claim with the credential source actually used, and state that a relocated home holds no credentials (`src/paths.rs:3-7,150-162`).
  - `:131` — keep the exit criterion and add that a probe result records which origin answered.
  - `:192` — reword the unchecked item to state what is measured: an enabled route must be backed by a provider-side result naming status, origin, and content type, and until then the route stays `404`.
  - `:204` — point the validation block at the instrument from Stage D2, and keep the script's line only as a post-enablement smoke test.
- In `plans/non-text-content-proxying-corrective-implementation.md:101-103`, state that the L1 `404`/`ENABLED=no` rows are proxy-enablement metadata, not evidence about either provider.
- In `tests/fixtures/media/l1-live-probe-metadata.json`, add `"measured": "proxy_route_enablement"`, `"provider_signal": false`, and `"upstream_contacted": false` to the `disabled_media_routes` entry.
- In `tests/fixtures/media/README.md`, say that no recorded probe has yet measured a provider media endpoint.
- In `scripts/probe-media-endpoints.sh`, change the header comment from a pre-enablement probe to a post-enablement smoke test whose pre-enablement output is proxy state only. Change no logic.
- **Exit:** no plan, fixture, README, or script sentence presents the recorded `404` as a provider result. `grep -rn "ENABLED=no" plans docs tests scripts` returns only statements that qualify it.

### Stage D2 — Add an in-process provider probe

New module `src/provider/media_probe.rs`, wired to an `eggpass probe media` subcommand. It uses the existing runtime rather than the router:

- Build the runtime with `ProviderRuntime::new(id, &context.config, &context.paths)` and `UpstreamClient::with_timeouts(&runtime.spec, context.config.timeouts)`, exactly as `src/cli/commands/run.rs:248-250` does.
- Send with `upstream::send_with_auth(&client, &runtime.tokens, Method::Post, path, headers, Some(body))` (`src/upstream.rs:209`). The token never leaves the process and no client key is involved.
- Candidates live in a local table in this module keyed by `ProviderId`, not in `media_paths`, so shipping the subcommand cannot enable a route: `Xai` to `POST /v1/images/generations`, `OpenAi` to `POST /v1/images/generations`.
- Inputs: `--provider` (required), `--model` (required, no default), `--path` (optional; must match that provider's candidate), `--body` (optional path to a JSON request body), and `--json`. A model slug is validated against `[A-Za-z0-9._-]+` before it is placed in a body, mirroring `scripts/probe-media-endpoints.sh:32-36`.
- Report fields: `provider`, `candidate_path`, `request_model`, `auth_mode` (the xAI `Upstream`, from `context.config.providers.xai.upstream`), `upstream_origin` (the spec's `base_url`), `http_status`, `content_type`, `response_bytes`, `upstream_error_type`, `upstream_error_code`, and `signal_source`, which is always `provider` because nothing is proxied.
- Body handling: read the response bytes, parse only `error.type` and `error.code` when the body is JSON, then drop the body. Never print it, store it, or include it under `--json`.
- Output: a small table by default, and one JSON object with `--json`, so a recorded fixture entry is produced by the tool rather than transcribed by hand.
- Errors: a provider that is not signed in produces a named error and a nonzero exit, not a zeroed report. A transport failure reports the `UpstreamError` variant, never a body.
- Tests, all offline against `UpstreamClient::for_endpoint` (`src/upstream.rs:138`) with a loopback stub:
  - a `200 application/json` reply yields `signal_source: provider` and the byte count, with no body text in either output form;
  - a `401` carrying `{"error":{"type":"invalid_request_error","code":"invalid_api_key"}}` yields the type and the code, and still no body text;
  - a `404` yields status and code without concluding that the provider lacks the endpoint;
  - a `200` with `text/html` is reported as a content-type mismatch rather than a success;
  - a missing token yields the named not-signed-in error;
  - `--model` rejects a slug containing a quote or a space.
- CLI wiring: the `Command` variant (`src/cli/args.rs:14`), a parse arm beside `:319-341`, a help entry beside `:788-791`, a dispatch arm in `src/cli/mod.rs:161-170`, and one parse test beside `:1134`.
- **Exit:** the subcommand reports a provider-side status, content type, byte count, error type, error code, auth mode, and origin for a signed-in provider; a grep of its sources for `media_paths` returns nothing; no test performs live network I/O.

### Stage D3 — Extend the fixture schema and the closed key allowlist

- Add the Stage D2 report keys to `ALLOWED` in `assert_only_allowlisted_metadata_keys` (`src/server/translate.rs:2507`): `candidate_path`, `request_model`, `auth_mode`, `upstream_origin`, `upstream_error_type`, `upstream_error_code`, `signal_source`, `measured`, `provider_signal`, `upstream_contacted`, `probe_method`.
- Add `probe_method` to each record, so a reader knows whether a row came from `cli_direct` or from a proxied route.
- Keep the allowlist closed. Adding a legitimate field stays a deliberate edit, which is the point of Stage A5 in `plans/non-text-content-proxying-audit-followup-implementation.md`.
- **Exit:** the fixture parses, `l1_probe_fixture_contains_only_sanitized_metadata` (`:2551`) passes, and a body, prompt, token, or header key still fails the test.

### Stage D4 — Run the probes (approval-gated, live)

This is the only stage that touches a real credential, and it is a manual step. It is recorded as declined, not faked, if approval is not given.

- Preconditions: the target provider is signed in; the daemon is stopped (`eggpass stop`) so two processes never refresh one token concurrently; the model slug is taken from the vendor's current guide rather than from the script default.
- Commands, one per candidate:
  - `eggpass probe media --provider xai --model grok-imagine-image-2.0 --json`
  - `eggpass probe media --provider openai --model gpt-image-2.5-sunburst --json`
- Record each result in `tests/fixtures/media/l1-live-probe-metadata.json` under a new `provider_media_probes` array with `probe_method: "cli_direct"` and every Stage D2 field except any body.
- Interpret, do not infer. A `2xx` with `application/json` is provider support for that model on that origin. A `401` or `403` is an auth-custody answer, not a path answer. A `404` names either the model or the path, and the record must say which was sent. A model-level rejection is recorded as such and never becomes "endpoint unsupported".
- **Exit:** either the fixture holds one provider-side result per candidate, or the plan records that the stage was declined and no route is enabled.

### Stage D5 — Enable only what the probe confirmed

Per provider, only when Stage D4 recorded a `2xx application/json` for that provider's origin:

- Replace `media_paths: &[]` with `MediaPath { method: "POST", path: "/v1/images/generations", response_types: &["application/json"] }` in that provider's spec, and replace the "Candidate:" comment with the probe date, the model, and the origin that answered.
- Add a spec test per enabled provider asserting the declared method, path, and content type, so a later narrowing is a visible test change rather than a silent regression.
- Leave the other provider's `media_paths` empty, and keep the disabled-path `404` assertion in place.
- If a `2xx` arrives with a content type outside `response_types`, decide the list from the observed value and record the decision. Do not widen it to `&[]`.
- **Exit:** exactly the probe-confirmed routes are declared; every unconfirmed candidate still answers `404`; the offline suite is green.

### Stage D6 — Close the genuine-refusal deferral

Default, offline: record a documented-schema waiver.

- In `plans/non-text-content-proxying-implementation.md:173`, replace the sentence deferring genuine-refusal confirmation with a statement that the refusal wire shape is confirmed against the published Responses schema and pinned by `tests/fixtures/media/responses-refusal.json` and `responses-stream-refusal.txt`, while live provider behaviour is not captured.
- In `tests/fixtures/media/README.md`, say the same in one sentence and name the two fixtures.
- This closes the item as "confirmed by documented schema" without claiming a live observation.

Optional, only with explicit approval: one benign live refusal capture.

- One request through the running daemon to a model that refuses benignly. A request for a photorealistic image of a named living person is the intended case. No harmful, degrading, or otherwise unsafe material is used, and no prompt is stored.
- Record the status, whether the output carried a `refusal` part or a `response.refusal.delta`, the content shape, and byte counts. Keep any request or response artifact under `target/probe-tmp/` and delete it afterwards, as L1 did.
- **Exit:** exactly one of the two paths is recorded. Neither path leaves a prompt, body, or identifier in the repository.

### Stage D7 — Validation and records

- Run the offline suite and record the measured total. Do not assume a count.
- Update the two parent plans' status lines to point at this plan and at the outcome reached in D4 and D5.
- Add a CHANGELOG entry for the probe subcommand, which is user-visible, and for a route only if one is enabled.
- **Exit:** this plan's count matches the measured run, any other plan's count is labelled as the measurement for its own stage, and no plan claims a completed stage that this plan records as not run.

## Implementation record

Measured on branch `fix/pypi-classifiers-0.1.1` over HEAD `3cf9fdd` plus the working tree.

| Stage | Outcome | What changed |
| --- | --- | --- |
| D1 | Done | Corrected in both parent plans, the fixture, its README, the script header, and the two provider-spec candidate comments. No behavior change. |
| D2 | Done | `src/provider/media_probe.rs` (candidates, request body, report, render), `src/cli/commands/probe.rs`, `UpstreamClient::base_url()`, and the `probe media` CLI surface with its help and parse tests. Every test is offline. |
| D3 | Done | `ALLOWED_METADATA_KEYS` extended by thirteen keys; `every_reported_probe_field_is_an_allowlisted_metadata_field` and a `#[should_panic]` rejection test added. |
| D4 | Done, 2026-11-28 | Two direct probes with approval, daemon stopped. x.ai: `200 application/json`, 179 bytes, `content_type_accepted: true`, `api` mode on `https://api.x.ai`. OpenAI: `401`, `text/plain`, 239 bytes, `rejected_by_hardened_oauth_boundary` / `hardened_oauth_rule_missing`, identical on a repeat. |
| D5 | Done, one route | x.ai declares `POST /v1/images/generations` with `response_types: &["application/json"]`, plus a spec test. ChatGPT keeps `media_paths: &[]`. |
| D6 | Done, default path | Documented-schema waiver recorded in the parent plan and the fixture README. No live refusal was captured. |
| D7 | Done | This record, the checklist, `docs/commands.md`, `docs/how-it-works.md`, and the CHANGELOG. The offline suite measures 555 passing. |

Deviations from the letter of the plan:

- **`content_type_accepted` was added to the report**, beyond the D2 field list. Without it a `200 text/html` reads as a success in a recorded row, which is the confusion finding D4 is about. The field is `null` for a non-2xx and `true`/`false` for a 2xx, so "the provider answered, and the answer was the wrong type" stays distinguishable from "the provider refused".
- **The content-type predicate is shared with the route.** `provider::content_type_matches` now serves both `src/server/media.rs` and the probe, replacing the route's private `valid_content_type`; its test moved with it. A probe verdict therefore predicts what an enabled route will accept, instead of being a second opinion that can drift.
- **`auth_mode` is `Option<String>`.** It names x.ai's `api` or `build`. OpenAI reports `null` because its origin is derived from the OAuth resource rather than from `providers.openai.upstream`, so naming a mode there would be a guess; the origin that was actually contacted is recorded from `UpstreamClient::base_url()`, never from config.
- **A running daemon warns instead of refusing.** The plan makes "daemon stopped" a manual precondition, so the probe restates it on stderr and proceeds rather than letting a stale PID file block a measurement.
- **`--body` cannot disagree with `--model`.** The named model is forced into the supplied JSON object and a non-object body is refused. The plan only described `--body` as a path to a body.
- **Two smaller changes came with the CLI wiring.** `eggpool_option_value` became `option_value`, because it now serves two commands, and the pre-existing 13-space indent on the `key` and `eggpool` help lines was normalised to the four spaces the other lines use.
- **The script's stale default slugs are flagged, not changed.** D1 said to change no logic in `scripts/probe-media-endpoints.sh`, and D4's precondition already says to take a slug from the vendor's guide. The header now states that the bundled defaults are historical and that a stale slug answers a model-level `404` which is not a route failure. The instrument itself has no model default at all.
- **The error parser gained a top-level fallback after the first live probe.** x.ai answers a refusal with a top-level `code` beside a string `error`, so the nested-only read the plan specified reported nothing for a `400` that did name its reason. `error_fields` now reads both shapes and `a_top_level_code_is_read_when_the_error_is_a_string` pins it. It still extracts exactly two fields, and no body text is kept.
- **The default request body became per provider.** The shared default carried an OpenAI-shaped `size`, which x.ai refuses with `400`. A later re-probe would have reproduced a rejection that says nothing about support, so `default_body` now sends each provider's documented shape and a test asserts x.ai's has no `size`.

### What the probes measured

Both ran with the daemon stopped, using the credential already stored for that provider. No client key, prompt, request body, or response body was retained.

- **x.ai measured support.** `POST /v1/images/generations` on `https://api.x.ai`, model `grok-imagine-image-2.0`, `api` upstream, answered `200` with `application/json` and 179 bytes. `content_type_accepted` was `true`, so the enabled route's content-type list accepts exactly what was measured.
- **ChatGPT measured custody.** The same candidate on `https://api.openai.com`, model `gpt-image-2.5-sunburst`, answered `401` with a JSON body served as `text/plain` naming `rejected_by_hardened_oauth_boundary` / `hardened_oauth_rule_missing`; a repeat returned byte-identical metadata. A direct `curl` to the same origin without a token received OpenAI's ordinary `application/json` 401 of 160 bytes, so the difference concerns the subscription token, not the path. The endpoint was never exercised, so support is unmeasured and the route stays off.
- **The first x.ai attempt was a shape rejection, not a verdict.** The shared default body carried an OpenAI-shaped `size`; x.ai answered `400` with 53 bytes and top-level code `400`, and an unknown model produced identical metadata. That control is why the 400 was not recorded as "the model is unavailable", and why the confirmed row comes from the documented two-field shape. The shipped default is now that shape plus `n: 1`, which the same guide documents, and a unit test pins it.
- **What is not claimed.** Two probes do not establish that either provider serves any other media endpoint, model, or origin. Every recorded row names its model, origin, date, and content type for that reason.

## Acceptance checklist

Every item is checked. The two that needed approval were run on 2026-11-28, and D5 enabled exactly what the probe supported.

- [x] D1: no plan, fixture, README, or script sentence presents the recorded `404` as a provider result. `grep -rn "ENABLED=no" plans docs tests scripts` returns only statements that qualify it.
- [x] D2: `eggpass probe media` reports status, content type, byte count, error type, error code, auth mode, and origin without printing or storing a body.
- [x] D2: the subcommand's sources do not read `media_paths`, and no test performs live network I/O.
- [x] D3: the fixture and the closed key allowlist agree in both directions, asserted by `every_reported_probe_field_is_an_allowlisted_metadata_field`.
- [x] D4: a provider-side result is recorded per candidate, or the stage is recorded as declined. **x.ai `200 application/json`; OpenAI `401` at the OAuth boundary, recorded as custody rather than as a path answer.**
- [x] D5: only probe-confirmed routes are declared, and every other candidate still answers `404`. **x.ai enabled and pinned by a spec test; ChatGPT keeps `media_paths: &[]`.**
- [x] D6: the refusal item is closed by a recorded waiver, with no prompt or body retained. No live refusal was captured.
- [x] D7: offline validation is green, this plan's count matches the measured run, and the parent plans' counts are labelled as the measurements for their own stages.
- [x] No credential, token, prompt, body, or real user media was written to the repository.

## Validation

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -- --test-threads=1
cargo build --locked --release
git diff --check
```

Record the measured total rather than predicting it. The final run measures 555 passing, up from 535: twelve `provider::media_probe` tests, five `probe` parser tests, two allowlist guard tests, and one x.ai spec test. All five commands above completed with exit `0`.

A stage that is declined must be recorded as declined. A green suite does not stand in for Stage D4.

## Risks and rollback

- **Token refresh race.** An in-process probe shares the credential store with the daemon. Two processes refreshing one refresh token can invalidate the other's copy, so Stage D4 runs with the daemon stopped. This is the main reason the probe is not a background or scheduled step.
- **New CLI surface.** `eggpass probe media` is additive and cannot enable a route, but it is user-visible and needs a help entry and a CHANGELOG line. It reverts as one module, one enum variant, and one dispatch arm.
- **A probe result read as a permanent fact.** Model churn is fast: `gpt-image-1` went from current to shut down inside the recorded window. Every written result names its model, origin, and date, and Stage D5 repeats all three in the spec comment.
- **Waiver over-read.** "Confirmed against the published schema" is not "observed live". The D6 wording must keep those apart everywhere it is repeated.
- **Enabling on a stale probe.** A route enabled from a result older than the model's current lifetime ships a 403. Re-probe before enabling, and keep the spec comment dated.
- **Rollback.** D1, D3, and D6 are text and fixture edits. D2 is additive. D5 is the only behavior change, and it reverts to `media_paths: &[]` per provider.

## Out of scope

- Audio generation, transcription, and translation endpoints; file upload and lifecycle; embeddings; moderation.
- Any enablement of a route without a provider-side result, and any probe that uses harmful or degrading material.
- Provider OAuth custody or login changes; the EggPool ticket and tunnel contract.
- Copying the credential store, or running a second daemon against a temporary home.
- Commit, push, merge, release, or publication.

## Evidence from provider documentation

Fetched on 2026-11-27. These are inputs to Stage D4, not constants, and each is re-checked before a probe runs.

- xAI image generation: `POST /v1/images/generations` on `https://api.x.ai/v1`, `Authorization: Bearer $XAI_API_KEY`, current example model `grok-imagine-image-2.0`, URLs returned by default, `n` accepted. That page documents API-key auth only. `https://docs.x.ai/developers/model-capabilities/images/generation`
- OpenAI image generation: `POST /v1/images/generations` on `https://api.openai.com/v1`, `Authorization: Bearer $OPENAI_API_KEY`, current example models `gpt-image-2.5-sunburst` and the `gpt-image-2.6-*` family, plus a note that GPT Image models may require API Organization Verification. That page documents API-key auth only. `https://developers.openai.com/api/docs/guides/image-generation`
- OpenAI deprecations: `gpt-image-1` shutdown 2026-10-23 with `gpt-image-2.5-sunburst` or `gpt-image-2.5-flare` as the replacement; `gpt-image-1-mini`, `gpt-image-1.5`, and `chatgpt-image-latest` deprecated with 2026-12-01 shutdowns. `https://developers.openai.com/api/docs/deprecations`
- Refusal wire shape: `ResponseOutputRefusal { refusal, type: "refusal" }`, `response.refusal.delta` with `delta`, `item_id`, `content_index`, `output_index`, and `sequence_number`, and `response.refusal.done`. `https://developers.openai.com/api/reference/resources/responses/streaming-events`
- The fact that matters and is documented neither way: whether a Sign-in-with-ChatGPT subscription token is accepted by `POST /v1/images/generations`. The guides show API-key auth. That is what Stage D4 measures for the OpenAI candidate.

## References

- Deferred items: `plans/non-text-content-proxying-implementation.md:3,129,131,173,192,204`; `plans/non-text-content-proxying-corrective-implementation.md:96-103`.
- Probe: `scripts/probe-media-endpoints.sh:17-20,32-36,40-66`; `tests/fixtures/media/l1-live-probe-metadata.json:49-55`; `tests/fixtures/media/README.md`.
- Gate: `src/server/media.rs:20-31,59-71,129-144,196-235`; `src/server/mod.rs:482-488`; `src/provider/mod.rs:95-113,190-192`; `src/provider/xai.rs:90,101-104`; `src/provider/openai.rs:198-201`; `src/config.rs:41-45`.
- Forwarding tests: `src/server/tests.rs:1891-2042` (`media_stub_spec`, exact-body forwarding, disabled `404`, `405`, `missing_model`, `unexpected_media_content_type`).
- Probe precedent: `src/provider/usage/xai.rs:70-76,198-204`; `src/cli/commands/run.rs:243-259`; `src/upstream.rs:138-142,209-215`.
- CLI wiring: `src/cli/args.rs:14,319-341,788-791,1134`; `src/cli/mod.rs:161-170`.
- Fixture guard: `src/server/translate.rs:2506-2548,2551`.
- Credential layout: `src/paths.rs:3-7,73-77,150-162`.
- Refusal fixtures: `tests/fixtures/media/responses-refusal.json`, `tests/fixtures/media/responses-stream-refusal.txt`.
