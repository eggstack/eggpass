# Non-Text Content Proxying — Audit Follow-up Corrective Plan

**Status:** Implemented on the uncommitted corrective tree (branch `fix/pypi-classifiers-0.1.1`, HEAD `3cf9fdd` plus working-tree changes) and validated: formatting, warning-free Clippy, 535 workspace tests, locked release build, and `git diff --check` all pass. The A1 record correction is in `plans/non-text-content-proxying-corrective-implementation.md`; A2-A5 and R1 are implemented in `src/server/translate.rs` and `src/server/tests.rs`. No commit, live probe, provider login, or media-route enablement was performed, and media routes remain empty.

**Basis:** Read-only audit of the uncommitted corrective tree described in `plans/non-text-content-proxying-corrective-implementation.md`. The audit accepted C1-C7, D1, and L1, and left five accuracy or coverage findings (A1-A5). While researching this plan, one residual silent-drop was also found outside the audit's scope (R1). Line numbers below refer to the current working tree and may move.

## Goal

Close the audit's accuracy and coverage gaps without changing any behavior that passed, and close one residual silent-drop of the same class the corrective work was meant to eliminate. Every measure is offline: docs, comments, tests, and one narrow projection fix. No live probe, no provider login, no media-route enablement, and no commit.

## Findings addressed

| # | Severity | Finding | Evidence | Effect |
| --- | --- | --- | --- | --- |
| A1 | Minor (accuracy) | The C2 plain-body intercept is latent, but the corrective plan calls it reachable | `src/server/chat.rs:208-209` treats `force_stream` as an event stream; `src/provider/openai.rs:187` sets `force_stream: true`; `src/server/aggregator.rs:97-104` already classifies a plain JSON body | The plan records a live-path fix where a non-streaming ChatGPT client already went through the aggregator. Behavior is correct; the record is not. |
| A2 | Minor (test robustness) | The C4 catalogue invariant can pass vacuously | `src/server/translate.rs:2396-2400` filters image models into an iterator with no non-empty guard | Removing `image` from every fixture model makes both provider loops assert nothing. |
| A3 | Minor (coverage) | The C5 table omits malformed-value arms | Validations at `src/server/translate.rs:70-118`, `182-200`, `221-247`, `368-395` have no table case | A regression in those named errors is not caught by the table that claims to pin every refusal. |
| A4 | Nit (coverage) | The recorded C3 probe combination is not the tested one | The table uses `["image"]` and `["audio"]` (`translate.rs:2110-2145`); the L1 record captured `["text","image"]` | The exact probed request is not pinned, though both take the same arm. |
| A5 | Nit (test robustness) | L1 sanitization checks only four key names | `src/server/translate.rs:2353-2381` asserts `request_body`, `response_body`, `prompt`, `response_text` are absent | A body or credential carried under any other key would pass. |
| R1 | Minor (pre-existing, invariant) | A `function_call` item without a `name` is silently dropped non-stream | `src/server/translate.rs:581-608` uses `filter_map` with `let name = ...?;`; `translate.rs:534-540` then yields empty content and `finish_reason: stop` | The response loses the tool call with no named error, violating the never-drop invariant. In a stream the name becomes `""` (`translate.rs:993-997`, `1048-1052`), which is unusable rather than dropped. |

## Stages

### Stage A1 — Make the C2 reachability record truthful and pin the native gate

- In `plans/non-text-content-proxying-corrective-implementation.md`, replace the C2 gap-row sentence "Reachable when a 200 body carries non-null error (plain-body path calls translator directly, chat.rs:263-274)" with: "Latent in the shipped configuration: the ChatGPT spec forces streaming (`src/provider/openai.rs:187`), so a non-streaming client's 200 body reaches `aggregate_responses`, whose JSON fallback already classifies an error object (`src/server/aggregator.rs:97-104`). The plain-body intercept is defensive parity for a non-forced-stream, non-native provider and is exercised by a test that sets `force_stream = false`."
- Replace the risk bullet's claim that the path "was a bug (empty success hid failure)" with the same distinction: a non-streaming ChatGPT client already surfaced the error through the aggregator; the intercept closes the latent path for any future non-forced-stream non-native provider.
- Add a comment above the intercept at `src/server/chat.rs:256-265` stating the gate and the reachability, so a later reader does not remove `!native` as redundant.
- Add one HTTP test in `src/server/tests.rs`, `a_native_provider_error_body_is_forwarded_byte_for_byte`:
  - Use `stub_spec` (xAI shape: `NativePaths::Both`, `RequestPolicy::default()`, so `force_stream: false`) via `harness`, not `chatgpt_stub_spec`.
  - Stub with `Reply::json(200, ...)`, which sends `application/json`.
  - POST a Chat Completions request for a model the xAI stub serves; assert the client status is 200 and the response body bytes equal the upstream body exactly.
  - This test fails if the `!native` gate is removed, because the body would then be classified and rewritten.
- **Exit:** no plan sentence claims the plain-body path is a live production path; the native forwarding test fails if `!native` is dropped. Do not change `chatgpt_stub_spec` or the production policy.

### Stage A2 — Make the C4 catalogue invariant non-vacuous

- In `every_advertised_image_model_is_accepted_for_every_provider_spec` (`src/server/translate.rs:2396-2425`), collect the filtered models into a `Vec` once, then assert `models.len() >= 2` with a message naming the fixture. Iterate `&models` inside the provider loop instead of cloning the iterator.
- **Exit:** a fixture with no image model, or with only one, fails the test. Translator image refusal and spec drift still fail as before.

### Stage A3 — Complete the C5 malformed-value table

Add cases to `refusal_arms_are_named_and_mappings_are_pinned_table_driven` (`src/server/translate.rs:2091`). Each case asserts the error code and a reason fragment, not merely the field name:

| Field | Input | Code | Asserts |
| --- | --- | --- | --- |
| `modalities` | `"text"` | `unsupported_parameter` | "must be an array containing only text" |
| `modalities` | `[]` | `unsupported_parameter` | "must contain text" |
| `modalities` | `["video"]` | `unsupported_parameter` | "no translated Chat Completions mapping" |
| `modalities` | `[1]` | `unsupported_parameter` | "no translated Chat Completions mapping" |
| `stream_options` | `"include_usage"` | `unsupported_parameter` | "must be an object containing only include_usage" |
| `reasoning_effort` | `1` | `unsupported_parameter` | "must be a string" |
| `max_tokens` | `"40"` | `unsupported_parameter` | "must be a non-negative integer" |
| `presence_penalty` | `"x"` | `unsupported_parameter` | "must be zero" |
| `logprobs` | `"yes"` | `unsupported_parameter` | "must be a boolean" |
| `response_format` | `{}` | `unsupported_parameter` | "requires a string type" |
| `response_format` | `{"type":"json_schema"}` | `unsupported_parameter` | "must be an object" |
| `response_format` | `{"type":"bogus"}` | `unsupported_parameter` | "unknown type" |

- Do not add no-op cases (`logprobs: false`, penalty `0`, `n: 1`/`1.0`, `modalities: ["text"]`); those are already pinned as accepted or omitted.
- For `max_tokens` and `reasoning_effort`, omit `max_output_tokens` and `reasoning` so the validation arm actually runs.
- **Exit:** every branch in the request-field validation has a table case that fails on its specific reason text; no new `#[test]` function is added.

### Stage A4 — Pin the recorded modalities combinations

- Add `("modalities", ["text","image"], "image_requires_responses")` and `("modalities", ["text","audio"], "audio_requires_responses")` to the same table.
- **Exit:** the exact combination in `tests/fixtures/media/l1-live-probe-metadata.json` (`chat_modalities_text_and_image`) is the combination the table pins.

### Stage A5 — Replace the L1 four-key check with a recursive allowlist

- In `l1_probe_fixture_contains_only_sanitized_metadata` (`src/server/translate.rs:2353`), add a local helper (not a `#[test]`) that walks every object in the fixture and asserts each key is in a closed allowlist. Keep the four explicit absent-key assertions.
- Allowed keys, from the current fixture: `record_type`, `captured_on`, `retained_material`, `probes`, `case`, `request_shape`, `http_status`, `content_type`, `response_bytes`, `error_type`, `error_code`, `classification`, `response_content_shape`, `finish_reason`, `content_part_type`, `text_part_count`, `field`, `values`, `value_shape`, `candidates`, `provider`, `enabled`.
- **Exit:** adding `body`, `messages`, `text`, `token`, `authorization`, or any other unlisted key anywhere in the fixture fails the test; the current fixture passes unchanged. Adding a legitimate metadata field requires extending the list deliberately.

### Stage R1 — Fail loud on a nameless function_call (extra residual, outside the audit)

Evidence: non-stream, `response_tool_calls` drops a `function_call` item whose `name` is absent or not a string (`src/server/translate.rs:581-608`); if it is the only item, the projection returns empty content with `finish_reason: stop` and no `tool_calls` (`translate.rs:534-540`). This is the never-drop class C1 closed for other item kinds. In a stream, both function-call arms default the name to `""` and announce a call (`translate.rs:993-997`, `1048-1052`), which is an unusable call rather than a silent drop.

- Non-stream: change `response_tool_calls` to return `Result<Vec<Value>, TranslateError>`. On a `function_call` item without a string `name`, return `unmappable_output_item` naming the item (`call_id`, else `id`, else "unknown"). Propagate with `?` at the call site (`translate.rs:534`).
- Stream: in both `response.output_item.added` and `response.output_item.done` function-call arms, before `register_tool_call`, if the name is missing or not a string, set `self.unmappable_item` with the item id and return `Vec::new()`. The existing terminal rule then emits the named terminal error only when nothing has been emitted, and preserves the normal terminal chunk otherwise.
- Tests: `a_nameless_function_call_is_named_not_dropped` (non-stream: code, message contains the item id, and the result is not an empty success) and `a_nameless_function_call_fails_loud_before_content` (stream: terminal `unmappable_output_item` chunk plus `[DONE]`, no empty-name tool call).
- **Exit:** no nameless `function_call` can produce empty content plus `stop`, or an empty-name tool call. The error is named and carries the item id.

## Validation

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -- --test-threads=1
cargo build --locked --release
git diff --check
```

A1 and R1 add three `#[test]` functions, so the expected total is **532 + 3 = 535** (root 489 + 3 = 492, auth library 32, integration 10, doctest 1). A2-A5 add cases to existing tests and one non-test helper, so they add no test functions. Record the measured total rather than assuming it; update the corrective plan's recorded 532 only after the new tests exist and pass.

Measured on the implemented tree: **535 passed, 0 failed** (root 492 + auth library 32 + integration 10 + doctest 1). The A1 test was mutation-checked: with the `!native` gate removed it fails on `503` versus `200`, and the gate was restored before the final run. The corrective plan's recorded count is now 535.

## Risks and rollback

- **A3/A4 over-pinning.** Assert the error code plus a reason fragment, never byte order or full messages. If a message is reworded, update the fragment deliberately.
- **A5 allowlist maintenance.** The closed list is the point: a new metadata field fails until reviewed. Keep it beside the test.
- **R1 over-refusal.** It applies only to a malformed upstream item, names the item, and is revertible independently. It does not change well-formed tool calls.
- **A1 test fragility.** Use the xAI-shaped `stub_spec` with `RequestPolicy::default()`; do not reuse `chatgpt_stub_spec`. Assert status and body bytes only.
- **Rollback.** Each stage is independent: A1 is plan text plus a comment and one test, A2-A5 are test-only, R1 is local to the output projection.

## Out of scope

- Live probes, provider logins, genuine-refusal capture, and media-route enablement; media routes stay empty.
- Any change to C1-C7's accepted behavior other than R1's nameless-item path.
- OAuth custody, EggPool contract, commit, push, merge, release, or publication.

## References

- C2: `src/server/chat.rs:57-58` (native), `:208-209` (`is_event_stream`), `:256-265` (intercept), `:295-297` (`upstream_failure`); `src/server/aggregator.rs:97-104` (JSON fallback), `:115-143` (`status_for_code`, `classify_plain`); `src/provider/openai.rs:187` (`force_stream`).
- Tests: `src/server/tests.rs:64-70` (`Reply::json` content type), `:258-273` (`stub_spec`), `:280-311` (`chatgpt_stub_spec`), `:1799` (native forwarding); `src/server/translate.rs:2034`, `:2091`, `:2353`, `:2396`.
- Projection: `src/server/translate.rs:534-540`, `:581-608`, `:993-997`, `:1048-1052`.
- Fixture: `tests/fixtures/media/l1-live-probe-metadata.json`; `tests/fixtures/media/README.md`.
- Corrective record: `plans/non-text-content-proxying-corrective-implementation.md` (C2 row and risk bullet, test count 535).
