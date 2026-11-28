# Non-Text Content Proxying — Corrective Follow-up Implementation Plan

**Status:** Corrective implementation complete; offline validation passed (formatting, warning-free Clippy, 535 workspace tests, locked release build, and whitespace checks). The refusal item is closed by a documented-schema waiver (`tests/fixtures/media/responses-refusal.json`, `responses-stream-refusal.txt`), and this corrective work enabled no media route; a later direct probe measured both providers and enabled x.ai's `POST /v1/images/generations`, recorded in `plans/non-text-content-proxying-deferred-closure-implementation.md`. No commit, push, merge, release, or publication was performed. Temporary key #22 was revoked and `target/probe-tmp/` removed; no probe credentials or raw live bodies remain in the workspace.

**Basis:** The original read-only review examined HEAD `3cf9fdd` (on top of audited baseline `3795089`); the corrective changes described here are uncommitted working-tree changes. The earlier review verdict was **PARTIAL** — 474/474 tests passed then, G1-G2/G4/G8-G10 were implemented and tested, G3/G5 partial, and G6/G7 pass-with-caveats. The L1 record below contains status, error-code, content-shape, and endpoint-enablement metadata only; it contains no credentials, prompts, request or response bodies, response text, user data, or secrets. This follow-up closes the identified gaps without regressing existing behavior.

## Goal

Restore both invariants of the parent plan without breaking the 474 passing tests or the live-verified paths:

1. **No silent drop.** Every content part, output item (including non-message items and annotations), request field, and upstream 'error' object either reaches the other side or produces a named 400/502.
2. **Truthful capabilities and docs.** What the catalogue and user docs claim matches what the translator, policies, and disabled routes actually do.

## Corrective gaps identified in the original review

| # | Gap at the reviewed baseline | Evidence | Effect before correction |
| --- | --- | --- | --- |
| C1 | Non-message output items (and annotations) are dropped silently; can yield empty content | 'src/server/translate.rs:444' (if kind is not message, continue); grep for web_search_call, file_search_call, code_interpreter, mcp_call, annotation across src/ returns no matches | G4 now forwards non-function tools upstream, so web_search_call / file_search_call items arrive and vanish; an only-those response becomes empty-string content, contradicting invariant 1. Only image/audio items error (translate.rs:428-437) |
| C2 | Upstream error object is discarded on the plain-body path | 'src/server/translate.rs:485' (let _ = error) replaces message with content-null plus finish_reason error, throwing away message and code | Same condition is surfaced on the aggregated path via aggregator classify_plain (aggregator.rs:109-125) mapped to statuses (chat.rs:220-236). Two paths treat one condition differently. Latent in the shipped configuration: the ChatGPT spec forces streaming (`src/provider/openai.rs:187`), so a non-streaming client's 200 body reaches `aggregate_responses`, whose JSON fallback already classifies an error object (`src/server/aggregator.rs:97-104`). The plain-body intercept is defensive parity for a non-forced-stream, non-native provider and is exercised by a test that sets `force_stream = false`. |
| C3 | Chat `modalities` and `audio` fields lacked a supported translated-path policy | Original code carried these fields; the sanitized probes below show HTTP 400 `invalid_request_error` with no code for `modalities:["text"]`, `modalities:["text","image"]`, and Chat `audio` output configuration. The selected policy is to omit text-only modalities as a no-op and refuse image/audio modalities and Chat audio configuration by name | These upstream errors are metadata evidence, not support for passing through media output; no standalone `modalities:["audio"]` probe was recorded |
| C4 | Catalogue/translator invariant test does not consult provider specs | 'src/server/translate.rs:1894-1917'; 'let _spec = crate::provider::spec_for(...)' at line 1909 is unused | Test cannot catch a spec regression (e.g. narrowed translator support vs advertised ResponsesOnly). Fixture tests/fixtures/media/chatgpt-models.json has exactly one entry |
| C5 | Stage 2 table-driven field test is missing | No test iterates CARRIED / refusal arms | modalities, audio, stream_options, service_tier, parallel_tool_calls can regress undetected. Stage 2 exit criterion unmet |
| C6 | Multi-part text is no longer byte-identical to pre-implementation | Old content_text joined text parts with newline into one input_text (verified via git show 3795089:src/server/translate.rs); new path emits one part per element (parts.rs:80-96, translate.rs:238-250) | String content and single-part arrays are byte-identical (same key set, serde_json default sorted keys, Cargo.toml:67 no preserve_order); two-text-part arrays now send two parts. No test pins either behaviour; byte-compat claim overreaches |
| C7 | 'n: 1.0' (float one) is refused | 'src/server/translate.rs:110-117' uses as_u64(), which returns None for floats | A float 1.0 for n yields unsupported_parameter instead of the intended n-equals-1 no-op |
| D1 | User docs falsely claim refuse-rather-than-dropping-silently for all fields | Code strip is correct and commented (translate.rs:68-70 before the refuse catch-all translate.rs:104-107; mirrored openai.rs:50-69, 14 fields, plus apply_policy chat.rs:359-361; xAI unaffected via empty-policy short-circuit chat.rs:343-350, test chat.rs:595-597). But docs/how-it-works.md:49-51 plus CHANGELOG line claim refusal for temperature, top_p, user, metadata plus 10 others | Users cannot learn from docs which fields are stripped by provider policy vs refused by name. Parent plan discloses the deviation; user docs do not |
| L1 | Live gaps still open | The sanitized fixture `tests/fixtures/media/l1-live-probe-metadata.json` records translated `input_audio` 400 (`audio_input_unavailable`, 117 bytes), two-text 200 (string/stop, 299 bytes), the three C3 400s (100/100/95 bytes, no error code), and xAI/OpenAI media candidates 404/disabled | Genuine refusal remains deferred for safety; no standalone `modalities:["audio"]` probe is recorded; this corrective work left both media routes disabled (x.ai's was measured and enabled later) |

## What already works and must not regress

- Input parts (G1/G2): parts.rs:14-46, parts.rs:56-155; image-only survives via translate.rs:277-281; tests parts.rs:211-247, translate.rs:1735.
- Tools (G4): convert_tool translate.rs:351-395; tests translate.rs:1795,1808.
- Streaming refusal plus terminal named error (G6): translate.rs:975-1010, translate.rs:1017-1034; tests translate.rs:1851,1868,1878. Emit a named terminal error chunk for an unmappable item only if no answer content has been emitted; after content, a tool call, or a refusal has been emitted, preserve the stream's normal terminal chunk under the inherited suppression semantics.
- Media routing (G8): media_paths empty on both providers (xai.rs:104, openai.rs:201); dispatch only in NotFound arm (mod.rs:482-488); verbatim forward plus Content-Type check plus ReleasingStream (media.rs:85-190); Response::stream (media.rs:186), never sse::stream (sse.rs:14-20 forces text/event-stream). Tests tests.rs:1741,1777,1794,1815,1832,1857.
- Limits/diagnostics (G9): 32 MiB default, 1-256 MiB clamp (http.rs:22-28,202-205; config.rs:746-751); 413 names bytes/MiB/cause/remedy (http.rs:565-573, test http.rs:866-887); missing_model before routing (chat.rs:32-35,384-391; media.rs:41-47), tests tests.rs:2027, chat.rs:612.
- The original review recorded 474/474 tests; the corrective tree now passes 535/535 workspace tests. Fixtures are synthetic-only (`example.invalid`, `fixture-model`), and the sanitized live-probe fixture contains metadata only.

## Design principles (inherited plus one addition)

1. Translate or fail; never drop. Parent principle 1, now extended to output items and the upstream error object.
2. Verbatim by default; translation only where shapes differ.
3. One projection — streaming and non-streaming share the C1/C2 mapping.
4. Facts, not hopes — C3 records the sanitized probe metadata and a chosen translated-path policy; the upstream 400s do not justify passing image/audio output through.
5. Fail before the model runs.
6. Docs are claims with tests. Any user-facing carried/stripped/refused statement names the exact field list and points at the code plus test that pins it (new for D1).

## Staged corrective implementation

### Stage C1 — Fail loud on non-message output items (invariant fix)

- In responses_to_chat_completion (translate.rs:420-493), replace the silent continue at translate.rs:444 for non-message items (except already-handled function_call / reasoning) with unmappable_output_item naming kind plus id, mirroring the image/audio arm (translate.rs:436-443).
- In ResponsesToChatStream translate_event (translate.rs:814-1080), mirror the same rule: record unmappable_item for the same kinds. Emit the named terminal error chunk only when no answer content has been emitted; once content, a tool call, or a refusal has been emitted, preserve the stream's normal terminal chunk under the inherited suppression semantics.
- Annotation policy: non-empty `output_text.annotations` cannot be represented by the Chat shape, so fail with `unmappable_output_item` naming the item; absent or empty annotation lists remain compatible. Synthetic tests cover non-stream projection and annotations nested in output-text, output-item, and terminal-response stream events; no live annotation body is retained.
- **Exit:** a web_search_call / file_search_call / mcp_call upstream item yields 502 `unmappable_output_item` (non-stream); a stream emits the named terminal error chunk plus `[DONE]` only before any answer content, tool call, or refusal has been emitted. After such output is emitted, keep the normal terminal chunk plus `[DONE]` rather than replacing it with an error chunk. New unit plus HTTP stub tests use synthetic fixtures (no live bodies).

### Stage C2 — Surface the upstream error object (parity fix)

- Shared HTTP error path: before translation, the plain-body handler classifies a non-null upstream error with `classify_plain` and maps it through `upstream_failure`; the aggregated path uses the same status/code mapping. Both preserve the upstream message and code.
- Selected shape: return the shared OpenAI-shaped HTTP error rather than the originally proposed 200 Chat-completion envelope with `finish_reason:error` and null content. The implementation prioritizes identical status/message/code behavior across plain and aggregated paths. The translator's envelope projection remains unit-tested for direct use, but the HTTP handler intercepts top-level provider errors first.
- **Exit:** a 200 body with non-null error surfaces the upstream message plus code on both plain and aggregated paths; status mapping matches classify_plain. Tests for both paths with a synthetic error-body fixture.

### Stage C3 — Resolve modalities / audio (plan-deviation fix)

- Prior sanitized C3 probes, recorded in `tests/fixtures/media/l1-live-probe-metadata.json`: `modalities:["text"]` returned HTTP 400 `invalid_request_error` with no code (100-byte response body); `modalities:["text","image"]` returned the same status/type without a code (100 bytes); Chat `audio` output configuration returned the same status/type without a code (95 bytes). No response text or raw body is retained.
- Chosen translated-path policy: omit a `modalities` list containing only `text` as a no-op; treat null `modalities` and `audio` values as unset and omit them; refuse image/audio modalities with named `image_requires_responses` / `audio_requires_responses` errors, and refuse non-null Chat `audio` output configuration with named `audio_requires_responses`, before calling upstream. No standalone `modalities:["audio"]` probe is recorded; the policy is explicit, not an inferred probe result.
- These live 400 responses describe observed upstream behavior; they do not justify passing generated media through Chat Completions. Use native Responses for image/audio output.
- **Exit:** text-only modalities are omitted; image/audio modalities and Chat audio configuration are refused by name; table-driven tests cover the policy (Stage C5).

### Stage C4 — Harden the catalogue/translator invariant test

- Make translate.rs:1894-1917 actually use spec_for per provider (remove the _spec dead binding at line 1909): iterate every provider spec and every catalogue model advertised with image, assert the translator accepts an image_url part for that provider's shape.
- Expand tests/fixtures/media/chatgpt-models.json beyond its single entry (synthetic slugs only) so the test exercises more than one model.
- **Exit:** narrowing translator image support or mislabelling a spec fails the test.

### Stage C5 — Add the missing Stage 2 table-driven field test

- One test iterates every entry of CARRIED (translate.rs:40-51), every refusal arm (stop, seed, logit_bias, prediction, web_search_options, function_call-into-tools guidance, functions, logprobs, penalties, n, stream_options), the response_format / reasoning_effort / token-limit mappings, and the unknown-field catch-all (translate.rs:104-107), proving each either appears in the stub-upstream bytes or returns its named error.
- Explicitly covers modalities, audio, stream_options (incl. non-include_usage key refusal), service_tier, parallel_tool_calls, tool_choice flattening.
- **Exit:** Stage 2 exit criterion met; C3 cannot regress.

### Stage C6 — Pin multi-part text behaviour (byte-compat narrowing)

- Decide and document: keep per-part emission (more faithful) and narrow the byte-compat claim to string content plus single-part arrays, OR restore the newline join for full compat. Recommended: keep per-part (correctness over bytes) plus amend the parent plan's byte-compatible line and add a test pinning two-text-parts into two input_text parts.
- **Exit:** a test pins the chosen behaviour; parent-plan byte-compat wording corrected if per-part is kept.

### Stage C7 — Accept n 1.0 float-one no-op

- In the n arm (translate.rs:110-117), accept any JSON number equal to 1 (u64 one or f64 1.0) as the no-op; keep refusing n greater than 1 / non-1 values with unsupported_parameter.
- **Exit:** unit test for n 1, n 1.0, n 2, n string-1.

### Stage D1 — Make docs truthful about strip-vs-refuse

- Update docs/how-it-works.md, docs/troubleshooting.md (including the `unsupported_content_part`, `unsupported_parameter`, `image_requires_responses`, `missing_model`, and `unmappable_output_item` entries), and CHANGELOG to separate provider-policy stripping from named translation refusals. List exactly the source-ordered 14 `REJECTED_FIELDS`: `background`, `conversation`, `max_tool_calls`, `metadata`, `moderation`, `multi_agent`, `prompt`, `prompt_cache_retention`, `safety_identifier`, `temperature`, `top_logprobs`, `top_p`, `truncation`, `user`. The how-it-works list is enclosed by stable `REJECTED_FIELDS` markers. Quote the code comment at `src/server/translate.rs:68-70` and link the `unsupported_fields_are_named_and_provider_rejected_fields_stay_stripped` regression test.
- A sync guard is implemented as a unit test that reads the stable marker region in `docs/how-it-works.md` and compares its ordered field names with OpenAI `REJECTED_FIELDS`.
- **Exit:** no user-facing sentence claims refusal for a stripped field; docs name the exact lists and the sync guard validates them.

### Stage L1 — Close the remaining live captures (gate for C3 plus fixtures)

- Sanitized metadata is recorded in `tests/fixtures/media/l1-live-probe-metadata.json`; it contains status/error/content-shape metadata and byte counts only, with no request or response bodies.
- Translated Chat `input_audio` returned HTTP 400 with `invalid_request_error` / `audio_input_unavailable` (117-byte response body), indicating upstream gating rather than local `unsupported_content_part`. A two-text-part Chat request returned HTTP 200 with string-shaped content and `finish_reason=stop` (299-byte response body).
- The prior C3 probes were run and are detailed under Stage C3: three HTTP 400 `invalid_request_error` outcomes without an error code (response bodies 100, 100, and 95 bytes). No standalone `modalities:["audio"]` probe is recorded.
- `scripts/probe-media-endpoints.sh` returned HTTP 404 with `ENABLED=no` for both x.ai and OpenAI candidate routes, so media routing was left disabled at that point. That is proxy-enablement metadata, not evidence about either provider: a candidate that no spec declares is refused before any upstream call.
- Genuine refusal is closed by a documented-schema waiver rather than a live capture: the wire shape is confirmed against the published Responses schema and pinned by `tests/fixtures/media/responses-refusal.json` and `responses-stream-refusal.txt`, while live provider behaviour is not captured. The original plan's Stage 0 capture set is therefore incomplete for images and image generation only. Stage 6 media candidates were left disabled by this corrective work: both proxy candidate paths returned HTTP 404 with `ENABLED=no`, which records proxy enablement and says nothing about either provider, so no provider-side result existed at that time. That was closed afterwards by `eggpass probe media`, specified in `plans/non-text-content-proxying-deferred-closure-implementation.md`: on 2026-11-28 x.ai answered `200 application/json` for `grok-imagine-image-2.0` on `https://api.x.ai` and `POST /v1/images/generations` is enabled there, while ChatGPT's candidate stays disabled because its `401` answers a credential-custody question, not a path question. The temporary probe key was uniquely rematched and key #22 revoked; `target/probe-tmp/` was removed. No raw live request/response bodies or probe credentials remain in the workspace.
- **Exit:** the sanitized fixture records confirmed probe metadata and C3's policy is covered by tests. Parent-plan Stage 0 genuine-refusal capture and Stage 6 route enablement were left deferred by this corrective work for the reasons above. Both were closed afterwards, and the closure is recorded in `plans/non-text-content-proxying-deferred-closure-implementation.md`: the refusal item by the documented-schema waiver, and one route by a direct provider probe.

## Acceptance checklist

- [x] C1: non-message upstream items (web/file-search, MCP, image/audio) never become empty string; non-stream calls return named `unmappable_output_item`, and streams emit its named terminal error only before answer content/tool/refusal output, otherwise preserving the normal terminal chunk.
- [x] C2: upstream error message plus code survive on both plain and aggregated paths with identical status mapping.
- [x] C3: text-only modalities are omitted as a no-op; null modality/audio values are treated as unset; image/audio modalities and non-null Chat audio configuration are refused by name; table-driven tests cover the policy.
- [x] C4: invariant test consults provider specs and fails on translator/spec drift; fixture has more than one model.
- [x] C5: table-driven field test covers every CARRIED entry and refusal arm.
- [x] C6: multi-part text behaviour pinned by test; byte-compat claim matches code.
- [x] C7: float 1.0 for n accepted as no-op; non-1 refused.
- [x] D1: docs plus CHANGELOG distinguish stripped (14 fields, named) from refused; sync guard in place.
- [x] L1: redacted live fixtures added where confirmed; probe results recorded; no credentials/prompts/user media in repo; remaining Stage 0 refusal and Stage 6 media-route captures are explicitly deferred.
- [x] Full validation green (see below); no commit/push/merge/release performed.

## Validation

The following offline checks passed on the uncommitted corrective tree:

    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace -- --test-threads=1    # 535 passed for this stage
    cargo build --locked --release
    git diff --check

The L1 probes were performed separately against the local daemon and are summarized above; final validation was offline. Probe command output was metadata-only. Any transient request/response artifacts and the temporary key were confined to gitignored `target/probe-tmp/`; key #22 was revoked after a unique rematch, then that directory was removed. No live probe, OAuth flow, or daemon restart was part of final validation.

## Risks and rollback

- C1 over-refusal. Refusing non-message items could break clients that tolerated their absence. Mitigation: the error names kind plus id so callers can retry natively; the output-projection change can be reverted if compatibility evidence warrants it.
- C2 status-mapping change. Surfacing upstream errors changes what clients see on a previously empty-success path. In the shipped configuration a non-streaming ChatGPT client already surfaced the error through the aggregator's JSON fallback; the plain-body intercept closes the latent path for any future non-forced-stream, non-native provider. Mapping reuses `classify_plain` so behaviour converges rather than invents.
- C3 compatibility. The three sampled upstream requests returned HTTP 400 `invalid_request_error` without codes; those outcomes do not establish behavior for every modality combination. The translated path omits text-only modalities and refuses image/audio output by name; use native Responses for generated media. A standalone `modalities:["audio"]` probe was not recorded.
- C4/C5 brittleness. Table-driven tests can over-pin. Keep assertions on (carried-appears-upstream) XOR (named error), not on byte order.
- Rollback. Each stage is local to translation/tests/docs except L1 fixtures (additive). Revert per-stage; media routes stay empty throughout.

## Out of scope

- Enabling any media route (still probe-gated empty); audio generation/transcription, file lifecycle, embeddings, moderation.
- Provider OAuth custody/login, EggPool contract, real-credential CI.
- Commit, push, merge, release, publication.

## References

Line numbers in the original-review evidence below refer to the reviewed baseline and may have moved in the corrective working tree.

- Parent plan: plans/non-text-content-proxying-implementation.md (goal, invariants G1-G10, Stages 0-9, deviations).
- Translation: src/server/translate.rs:40-51 (CARRIED), :68-70 (strip plus comment), :104-107 (catch-all), :110-117 (n), :190-207 (reasoning_effort), :238-250,277-281 (message arms), :311-338 (response_format), :351-395 (convert_tool), :420-493 (output projection; :444 continue, :482-486 error discard), :658-1080 (ResponsesToChatStream; :975-1010 refusal, :1017-1034 terminal error), :1894-1917 (invariant test).
- Parts: src/server/parts.rs:14-46, :56-155, :211-247.
- Routing/policy: src/server/chat.rs:32-35 (missing_model), :220-236 (status mapping), :263-274 (plain path), :343-361 (apply_policy), :384-391 (missing_model helper); src/server/mod.rs:482-488 (NotFound-only media dispatch); src/server/media.rs:41-47, :85-190; src/server/aggregator.rs:109-125; src/server/http.rs:22-28,202-205,565-573; src/config.rs:746-751.
- Providers: src/provider/mod.rs:301-304; src/provider/openai.rs:50-69 (REJECTED_FIELDS), :103 (input_modalities), :201 (media_paths); src/provider/xai.rs:104 (media_paths).
- Tests/fixtures/docs: src/server/tests.rs:1741,1777,1794,1815,1832,1857,2027; tests/fixtures/media/ (plus README); scripts/probe-media-endpoints.sh; docs/how-it-works.md:49-51; docs/troubleshooting.md; CHANGELOG.md.
