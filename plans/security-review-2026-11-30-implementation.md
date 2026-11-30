# Security and Code-Quality Review — Corrective Implementation Plan

**Status:** Implemented and committed on `fix/pypi-classifiers-0.1.1` as five
commits in the order below, each one verified to build and pass on its own:
`d5fbc62` (F1), `d051c21` (F4), `d6c3841` (F3), `882abeb` (F2), `3c56070` (F5).
Nothing is pushed, published or released. Reviewed revision: `2c87b85` on
`fix/pypi-classifiers-0.1.1`, an ancestor of `origin/main` at `7d015db`.

**Basis:** Read-only review of the security-relevant surfaces — credential and
token storage, HTTP parsing, upstream forwarding, the key store, configuration,
self-update, the installer, and CI — plus a sweep of every production
`unwrap`/`expect`/`panic!` site. Five findings were accepted: one medium,
one low-medium, two low, and one minor. No critical defect was found; the
credential store, key store, request gate, header stripping, PKCE flow, EggPool
contract, and self-update path all passed inspection. Line numbers refer to
`2c87b85` and may move.

**Why one plan:** all five findings come from one review and share a reference
set. The stages are independent except that F1 and F4 both touch
`read_body`/`handle_connection` and must be done in that order.

## Goal

Close the five findings with the smallest change that removes each defect,
without altering behavior that passed the review, adding a dependency, or
touching a provider integration. F1 and F4 are server behavior; F2 is CI
hardening; F3 is documentation that contradicts the code; F5 is a CLI launch
bug. Every measure is local and testable offline: no live probe, no provider
login, no release, no publish, no commit.

## Findings addressed

| # | Severity | Finding | Evidence | Effect |
| --- | --- | --- | --- | --- |
| F1 | Medium | HTTP message framing is never validated: an unparseable `Content-Length` yields an empty body without consuming bytes, duplicate `Content-Length` headers take the first, and `Content-Length` beside `Transfer-Encoding: chunked` is accepted | `src/server/http.rs:629-634` (`lookup` is `.find()`), `:641-645` (TE wins, CL not rejected), `:647-650` (parse failure returns `Ok(Vec::new())`), `:313-330` (keep-alive loop) | Unread body bytes are parsed as the next request head on the same connection. Not an auth bypass — the next request is authorized from its own headers — but eggpass and a front end can disagree about message boundaries. Highest exposure behind a reverse proxy on a non-loopback bind. |
| F2 | Low–Medium | Publish workflows hold credentials while referencing actions by mutable tag | `.github/workflows/publish-crates.yml:33,43,65`; `publish-eggpass-auth.yml:30,40,66`; `publish-eggpass-auth-pypi.yml:120,324` with job-level `id-token: write` at `:315-316`; contrast `release.yml:31` and `ci.yml:65`, which pin full SHAs | Whoever controls a tag runs code with `CARGO_REGISTRY_TOKEN` or the PyPI OIDC identity. Mutable-tag exposure, not evidence of compromise. |
| F3 | Low (doc) | The `api_key` field doc says an empty value accepts anything; the code refuses everything when no key source is configured | `src/config.rs:347` against `src/server/mod.rs:509-527` and `:405-413`; the same stale model survives in `docs/plans/cli-spec.md:618-621` | An operator reasoning from the contract builds the wrong model of exposure: the code is stricter than documented, and `cli-spec` says revoking the last key reopens the endpoint, which is the opposite of `src/cli/commands/key.rs:108-118`. |
| F4 | Low | No whole-request deadline and a single global connection cap; the body buffer is allocated from the declared length | `src/server/http.rs:40-41` (120 s per read), `:47` (256 connections), `:316` (`set_read_timeout`), `:661` (`vec![0u8; length]`) after the gate at `:494-509` | A peer dribbling a head holds a thread indefinitely; 256 such connections stall the listener. The default loopback bind and the post-head key check limit exposure, and only authenticated clients reach the allocation. |
| F5 | Minor | `$EDITOR`/`$VISUAL` values containing arguments fail to launch | `src/cli/commands/edit.rs:19-21` (`Command::new`), `:42-48` (verbatim value); contract at `docs/commands.md:175` | `EDITOR="vim -u NONE"` or `EDITOR="code -w"` fails with ENOENT. Not an injection risk: no shell is involved. |

## Stages

### Stage F1 — Reject ambiguous framing instead of guessing

Replace the ad-hoc header lookups in `read_body` (`src/server/http.rs:622-664`)
with one framing decision taken before any body byte is read or allocated.

Decisions taken (do not re-litigate during implementation):

- Duplicate `Content-Length` values that are **equal** are accepted; any
  difference is refused. RFC 9112 §6.3 permits either rejecting all duplicates
  or accepting an equal set; equal duplicates occur in the wild from header
  rewriting, and refusing them would break clients that are otherwise correct.
- `Content-Length` must be all ASCII digits. `str::parse::<usize>` also accepts
  a leading `+`, which is not valid `Content-Length` syntax and may be framed
  differently by a proxy, so it is refused with the other unparseable values.
- `Transfer-Encoding` and `Content-Length` together are refused rather than
  resolved. The server cannot know which framing a proxy in front of it used.
- `Transfer-Encoding` header lines are combined in order (RFC 9112 §6.1), then
  the coding list is parsed; the only accepted list is exactly `chunked`. The
  current `contains("chunked")` also matches `xchunked` and `gzip, chunked`.
- A framing refusal reuses the existing `400` body and code
  (`malformed_body()`, `http.rs:557-562`) and closes the connection through the
  existing `BodyError::Malformed` arm (`http.rs:511-514`). No new error code is
  introduced in this stage.

Framing table to implement as a private `fn framing(headers: &[(String, String)])`
returning a small enum (`None`, `Length(usize)`, `Chunked`) or
`BodyError::Malformed`:

| Headers present | Result |
| --- | --- |
| neither | empty body, as today |
| one or more equal `Content-Length`, all digits, within `max_body_bytes` | `Length(n)` |
| duplicate `Content-Length` with any difference | `400`, close |
| `Content-Length` that is not all ASCII digits (empty, `abc`, `-1`, `+5`, `5 5`, overflow) | `400`, close |
| `Transfer-Encoding` whose combined coding list is exactly `chunked` | `Chunked` |
| any other coding list, including `gzip, chunked`, `chunked, gzip`, `xchunked`, an empty list | `400`, close |
| `Transfer-Encoding` with any `Content-Length` | `400`, close |

Steps:

- Add `fn all_values<'a>(headers: &'a [(String, String)], name: &str) -> Vec<&'a str>`
  beside the current `lookup` closure and use it for both `Content-Length` and
  `Transfer-Encoding`; keep `lookup` for `Expect`.
- Check the length against `max_body_bytes` before reading, as today, so the
  `413` path is unchanged.
- Leave `read_chunked_body` (`http.rs:679-724`) as it is; it already consumes the
  trailer section and bounds each chunk.

Tests:

- `framing_decisions_are_table_driven` — one case per row above plus the two
  duplicate-equal and duplicate-conflicting cases. Direct unit test of
  `framing`, in the `mod tests` at `http.rs:855`.
- `a_malformed_content_length_cannot_prefix_the_next_request` — socket-level:
  open the server with a configured key, write a `POST` with
  `Content-Length: abc` immediately followed by a complete second request in the
  same write, and assert exactly one response (`400`, `malformed_body`) followed
  by EOF. **The request must pass the gate**, so this test needs a key; through
  an unauthenticated endpoint the connection would close regardless and the test
  would pass for the wrong reason.
- `a_conflicting_content_length_is_refused` and
  `content_length_alongside_chunked_is_refused` — the same shape, one header
  variance each.
- Keep `keep_alive_connections_serve_more_than_one_request`
  (`src/server/tests.rs:1298`), the chunked tests, and the `413` test green.

**Exit:** every ambiguous shape above answers `400` and closes without
consuming a body; a well-formed `Content-Length` or `chunked` request is
unaffected; the two-requests-on-one-connection case still works when both are
well formed. Do not touch the gate, the body cap, or `read_chunked_body`.

### Stage F2 — Pin the actions that can reach a publish credential

Resolve each tag to its current commit and replace the tag reference with the
full 40-character SHA, matching `release.yml`'s style. Record the resolution
date and the tag-to-SHA mapping in this section when the work is done, so a
reviewer can audit the pins without leaving the repository.

| Workflow | Reference | Why it matters |
| --- | --- | --- |
| `publish-crates.yml:33` | `actions/checkout@v4` | runs before `cargo publish` |
| `publish-crates.yml:43` | `Swatinem/rust-cache@v2` | runs in the same job as the token |
| `publish-eggpass-auth.yml:30` | `actions/checkout@v4` | crate publish job |
| `publish-eggpass-auth.yml:40` | `Swatinem/rust-cache@v2` | same job as `CARGO_REGISTRY_TOKEN` (`:66`) |
| `publish-eggpass-auth-pypi.yml:29,107,141` | `actions/checkout@v4` | build matrix |
| `publish-eggpass-auth-pypi.yml:33,111,145,177` | `actions/setup-python@v6` | build matrix |
| `publish-eggpass-auth-pypi.yml:120` | `PyO3/maturin-action@v1` | builds the wheels |
| `publish-eggpass-auth-pypi.yml:129,165,298` | `actions/upload-artifact@v4` | artifact handoff into the publish job |
| `publish-eggpass-auth-pypi.yml:181,318` | `actions/download-artifact@v4` | artifact handoff into the publish job |
| `publish-eggpass-auth-pypi.yml:324` | `pypa/gh-action-pypi-publish@release/v1` | receives the OIDC token from `:315-316` |

Resolution (run at implementation time, record the output):

```sh
gh api repos/actions/checkout/commits/v4 --jq .sha
gh api repos/actions/setup-python/commits/v6 --jq .sha
gh api repos/actions/upload-artifact/commits/v4 --jq .sha
gh api repos/actions/download-artifact/commits/v4 --jq .sha
gh api repos/Swatinem/rust-cache/commits/v2 --jq .sha
gh api repos/PyO3/maturin-action/commits/v1 --jq .sha
gh api repos/pypa/gh-action-pypi-publish/commits/release/v1 --jq .sha
```

Resolved 2026-11-30 against the GitHub API; every reference below is pinned in
the working tree.

| Reference | Commit |
| --- | --- |
| `actions/checkout@v4` | `11d5960a326750d5838078e36cf38b85af677262` |
| `actions/setup-python@v6` | `ece7cb06caefa5fff74198d8649806c4678c61a1` |
| `actions/upload-artifact@v4` | `ea165f8d65b6e75b540449e92b4886f43607fa02` |
| `actions/download-artifact@v4` | `d3f86a106a0bac45b974a628896c90dbdf5c8093` |
| `Swatinem/rust-cache@v2` | `d1527c8f67ef9af357290475d4af4b0fab8f12e0` |
| `PyO3/maturin-action@v1` | `e83996d129638aa358a18fbd1dfb82f0b0fb5d3b` |
| `pypa/gh-action-pypi-publish@release/v1` | `7245906fb61fa33a13554f9d5fb856fe61758086` |

Three of these already appear in `release.yml` — `actions/checkout`,
`actions/upload-artifact`, and `actions/download-artifact` — which is the
consistency check that the pins are the same commits that workflow already
trusts. 18 references were pinned in total: 2 in `publish-crates.yml`, 2 in
`publish-eggpass-auth.yml`, and 14 in `publish-eggpass-auth-pypi.yml`.
`actionlint` passes on all three.

Notes:

- Pin every occurrence, not just the first in each file; a partially pinned file
  is the failure mode this stage exists to prevent.
- `ci.yml` and `python-auth.yml` also float tags but hold no publish credential.
  Pinning them is optional consistency work, not part of this stage's exit.
- Do not add a dependency bot in this stage; if pin maintenance is wanted, that
  is a separate decision.

**Exit:** `grep -n 'uses:' .github/workflows/*.yml` shows a full SHA for every
reference in the three files above, no `@v\d` remains in them, and each workflow
still parses as YAML. If `actionlint` is installed, it passes; otherwise parse
with `python3 -c 'import sys,yaml; [yaml.safe_load(open(p)) for p in sys.argv[1:]]' .github/workflows/*.yml`.
Optional end-to-end check: dispatch `publish-crates.yml` with `dry_run=true`,
which runs `cargo package` without the token being used to publish.

### Stage F3 — Make the key documentation match the enforced rule

Two locations carry the stale model; a third carries it only as history.

- `src/config.rs:347` — replace
  `/// Key clients must present. Empty means "accept anything".` with a
  statement of the enforced rule: the static key is accepted alongside issued
  keys; when both are absent the server refuses every request and `eggpass run`
  will not start. Name the three presentment forms (`Authorization: Bearer`,
  `X-Api-Key`, and the `key` query parameter) only if the surrounding comment
  can stay short; the field is documented in `docs/configuration.md:59,83`.
- `docs/plans/cli-spec.md:617-621` — point 7 currently claims the endpoint
  "accepts anything" while the store and config key are empty, calls that "the
  safe default for a loopback socket", and says revoking the last key "puts the
  endpoint back to open". All three clauses are wrong: `keys_configured` is
  `!api_key.is_empty() || !keys.is_empty()`; `is_authorized` returns `false`
  when nothing is configured, the gate answers `401 no_api_key`, and the CLI prints
  "Every request is now refused" (`src/cli/commands/key.rs:108-118`). Rewrite the
  point to state that a server with no key source refuses everything, that
  revoking the last issued key closes it, and that the command says so.
- Leave `docs/plans/research.md:526` and
  `docs/plans/shipped-2026-11-13.md:282,550` alone: `docs/plans/README.md`
  already marks them as historical, and rewriting a record of what was believed
  or shipped on a past date would make the record less trustworthy. If a reader
  could still mistake them for current behavior, that is a `docs/plans/README.md`
  line, not a change to the history.

**Exit:** `grep -rn 'accept anything\|accepts anything' src docs` matches only the
two historical records; the `api_key` field comment and `cli-spec.md` agree with
`server/mod.rs:509-527` and `cli/commands/key.rs:108-118`; no user-facing
document says an empty key opens the server.

### Stage F4 — Bound a request and stop allocating from a declaration

Two changes in the same connection path as F1. Do this stage after F1 so the
framing decision is already in place.

Deadlines:

- Add `head_timeout_seconds` (default 60) and `body_stall_timeout_seconds`
  (default 120) to `ServerLimits` (`src/config.rs:279-288`), the raw config
  struct (`:577-580`), the application block (`:743-758`), the template
  (`:424-430`), the `HttpServer` builder (`src/server/http.rs:190-198`), and the
  wiring at `src/server/mod.rs:192-197`.
- Semantics: the head gets one absolute budget measured from the first byte;
  the body gets a **no-progress** budget that resets on every successful read.
  A total body deadline is deliberately not used: a legitimate multi-megabyte
  media upload on a slow link can take longer than any fixed total while still
  making steady progress.
- Head expiry closes the connection silently, matching the existing idle path
  (`http.rs:320-322`) rather than writing a response to a peer that may not be
  reading; the write path is bounded by `write_timeout_seconds` but a response
  adds nothing a proxy cannot infer from the close. Record this choice in the
  comment above the loop.
- Implementation: thread the two durations into `handle_connection` and
  `read_request` alongside `max_body_bytes`, and have `SocketReader::fill`
  callers set `set_read_timeout` to the smaller of the idle and remaining budget
  before each read. `SocketReader` already owns the socket, so no new type is
  needed.

Allocation:

- Replace `let mut body = vec![0u8; length]` (`http.rs:661`) with an
  incremental read: `Vec::with_capacity(length.min(64 * 1024))`, then
  `reader.by_ref().take(length as u64).read_to_end(&mut body)`, then require
  `body.len() == length` and map a short read to the same
  `UnexpectedEof` the current `read_exact` produces.
- Keep the `length > max_body_bytes` check where it is, so `413` behavior and its
  message do not change.

Explicitly not in this stage: a per-peer connection cap. `peer_addr` cannot
distinguish EggPool-forwarded clients from each other — all tunnel traffic
arrives from the local forwarder (`docs/eggpool.md`) — so a naive per-peer cap
would throttle every tunneled client together. That needs its own design; the
deadline above is what removes the indefinite-hold problem.

Tests:

- `a_stalled_head_is_closed_at_the_head_deadline` — construct the server with
  sub-second durations through the builder, send a partial head, and assert the
  connection closes without a response.
- `a_stalled_body_is_closed_at_the_stall_deadline` — send a valid head with a
  `Content-Length`, then one byte and silence.
- `a_slow_but_progressing_body_is_accepted` — send a body in paced writes that
  together exceed the head deadline but never stall longer than the body budget;
  assert `200`. This is the test that would fail if the body used a total
  deadline.
- Keep the existing `413`, keep-alive, and chunked tests green; confirm the
  template round-trip test (`config.rs:1519`, "template without key") still
  covers every field by extending it only if it enumerates keys.

**Exit:** no client can hold an accepted connection by dribbling bytes past the
head budget or stalling mid-body; a progressing upload still succeeds; the body
buffer grows with bytes received, not with the declared length; the config
template and `docs/configuration.md:62-64` list both new settings.

### Stage F5 — Launch editors that carry arguments

- Split the `$EDITOR`/`$VISUAL` value into a program and arguments with a small
  private function (e.g. `split_editor_command(&str) -> Result<Vec<String>, String>`),
  used by `pick_editor` (`src/cli/commands/edit.rs:42-48`) and consumed by
  `Command::new(&parts[0]).args(&parts[1..]).arg(&path)` (`:19-21`).
- Rules: whitespace separates words; single and double quotes group and are
  removed; a backslash escapes only a quote, a backslash, or whitespace, and is
  otherwise literal, so `"C:\Program Files\ed\ed.exe"` and `C:\tools\ed.exe`
  both survive (`\P` and `\e` remain literal). Never invoke a shell.
- An unbalanced quote is an error naming the variable and its value, not a
  silent fallback to `vi`: launching the wrong editor hides the typo. An empty
  or whitespace-only value still falls through to the next of `$VISUAL`,
  `helix`, `vim`, `nano`, `vi`.
- Update `docs/commands.md:175` to say arguments are allowed and to give
  `EDITOR="code -w"` as the example.

Tests (unit tests beside the splitter):

- `vim -u NONE` → `["vim", "-u", "NONE"]`
- `"path with spaces/ed" -f` → `["path with spaces/ed", "-f"]`
- `C:\tools\ed.exe` → one element, backslashes preserved
- `"C:\Program Files\ed\ed.exe"` → one element with the path intact
- `"unbalanced` → error naming the value
- `   ` → empty result, falls through

**Exit:** `EDITOR="vim -u NONE"` opens the editor with the flag and the config
path appended last; a quoted path with spaces works; an unbalanced quote is
reported; no code path reaches a shell.

## Recommended order

1. F1, then F4 — same code path, framing first.
2. F3 — documentation only, and it is what an operator reads while F1/F4 change
   server behavior.
3. F2 — independent; needs network access to resolve the pins and a decision to
   run the optional dry-run dispatch.
4. F5 — independent.

Each stage is a separate commit with an imperative, sentence-case subject
(`server: refuse ambiguous request framing`, `ci: pin publish actions to commit
SHAs`, `docs: state the key requirement the code enforces`,
`server: bound request reads and allocate from received bytes`,
`cli: accept editor arguments in EDITOR and VISUAL`), and each must build and
pass on its own so the history stays bisect-safe. Do not combine F1 and F4 into
one commit: the framing refusal and the deadline are independently revertible.

## Validation

Run after each stage, and after the whole set:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace -- --test-threads=1
cargo build --locked --release
git diff --check
```

Plus, for F2:

```sh
grep -n 'uses:' .github/workflows/*.yml
python3 -c 'import sys,yaml; [yaml.safe_load(open(p)) for p in sys.argv[1:]]' .github/workflows/*.yml
```

Record the measured test count before the first change and after each stage
rather than predicting it. F1 adds roughly four tests, F4 three, F5 six; the
exact numbers depend on whether cases are table rows or separate functions.
Do not edit any recorded count in an earlier plan unless the tests described
there have changed.

Measured: 556 passing before the first change (513 unit, 32 `eggpass-auth`,
10 `oauth_stub`, 1 doc-test) and 569 after all five stages, so 13 tests were
added: four framing/refusal tests in `http.rs`, three deadline tests, two
configuration tests, and four editor-splitter tests.

Per commit, measured on each tree rather than inferred: `d5fbc62` 560 (517
unit, 32 `eggpass-auth`, 10 `oauth_stub`, 1 doc-test), `d051c21` 565,
`d6c3841` 565, `882abeb` 565, `3c56070` 569. `cargo fmt --all -- --check`,
`cargo clippy --workspace --all-targets -- -D warnings` and the test suite
pass at all five, so a bisect lands on a buildable, passing tree.

`cargo build --locked --release`, `git diff --check`, `actionlint` and a YAML
parse of every workflow pass at the final tree.

## Risks and rollback

- **F1 strictness.** Refusing `Content-Length` with `Transfer-Encoding`, a
  leading `+`, or a non-final `chunked` coding is stricter than the current
  behavior. Each is an explicit `400` with the existing body, and the refusal
  is revertible on its own; no accepted request shape regresses.
- **F1 test false pass.** The socket test must authenticate, or the refusal it
  observes could come from the gate instead of the framing decision. Assert the
  status and the `malformed_body` code, not just the close.
- **F2 pin staleness.** A pinned SHA does not move with a security fix. Record
  the resolution date in this plan and refresh at each release; do not let the
  pins decay silently.
- **F4 aggressive defaults.** 60 s for a head and 120 s without body progress
  are generous for real clients; both are configurable and clamped like the
  existing limits. A slow-but-steady upload must keep working — that is the
  test the design exists to protect.
- **F4 buffer rewrite.** An incremental read must preserve the current
  `UnexpectedEof` on a short body; assert the length equality explicitly, since
  `read_to_end` returns `Ok` at EOF.
- **F5 tokenizer.** Keep the escape rule minimal and unit-tested, and never pass
  the value through a shell. An unbalanced quote is an error, not a fallback.
- **Rollback.** F2, F3, and F5 are independent files. F1 and F4 are separate
  commits on the same functions, so either can be reverted without the other.

## Out of scope

- `src/provider/usage/codex_app_server.rs:43`: a `codex` resolved through
  `PATH` receives provider tokens. Exploiting it requires the ability to write
  to a directory earlier in `PATH` than the real binary, which is the same
  privilege that can read the credential store. Recorded, not planned.
- The roughly 830 `unwrap`/`expect` occurrences: production paths were swept and
  are clean; the rest are test fixtures.
- The documented SHA-256 integrity-not-authenticity model for updates and the
  installer: stated design, not a defect.
- A per-peer connection cap, for the EggPool reason in F4.
- OAuth custody, the EggPool wire contract, provider logins, live probes, media
  route enablement, release, publication, or pushing anything.
- Rewriting the historical research and shipped records.

## References

- Framing: `src/server/http.rs:457-465` (`BodyError`), `:482-518` (`read_request`
  and its refusal arms), `:557-562` (`malformed_body`), `:622-664` (`read_body`),
  `:679-724` (`read_chunked_body`), `:298-333` (`handle_connection`);
  `src/server/tests.rs:1298` (keep-alive).
- Limits: `src/config.rs:279-288`, `:424-430`, `:577-580`, `:743-758`;
  `src/server/http.rs:40-47`, `:159-198`; `src/server/mod.rs:192-197`.
- Key enforcement: `src/server/mod.rs:405-413`, `:509-527`;
  `src/cli/commands/key.rs:108-118`; `docs/configuration.md:59,83`.
- Editor: `src/cli/commands/edit.rs:13-60`; `docs/commands.md:175`.
- CI: `.github/workflows/publish-crates.yml`, `publish-eggpass-auth.yml`,
  `publish-eggpass-auth-pypi.yml`; pinning precedent in `release.yml:31,59,128`
  and `ci.yml:65`.
- Historical records left unchanged: `docs/plans/research.md:526`,
  `docs/plans/shipped-2026-11-13.md:282,550`, and the status note in
  `docs/plans/README.md`.
