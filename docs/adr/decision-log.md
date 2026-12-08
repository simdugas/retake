# Decision log (working notes, not ADRs)

Tentative answers from design sessions. Promoted to ADRs once settled.

This file holds the rounds recorded before ADR 0016. Later rounds are files of their own in
[`decisions/`](decisions/), named `YYYY-MM-DD-<slug>.md`, so the directory lists them in
order and no pull request edits this file
([ADR 0016](0016-merging-pull-requests.md) item 6). A cited row, such as "decision log N1",
is in this file or there.

## Cassette format — Round 1 (2026-11-30)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| Q1 | Primary reader | Human readability via `retake diff` first (not raw git/GitHub diffs), then Retake itself | Accepted (revised in R2-A) |
| Q2 | Granularity | One file per test | Accepted; parametrized cases see R2-B |
| Q3 | Raw vs normalized | Store raw exchanges; normalized model, matching and diffs are derived at replay time (normalizer upgrades apply to old cassettes for free) | Accepted |
| F1 | Meaning of "raw" | Semantically exact (JSON values preserved; key order/whitespace not). Note: preserve number precision (no float re-formatting) | Accepted |
| F2 | Request vs response | Same rule for both | Accepted |
| F3/Q5 | Stream fidelity | (b) Parsed SSE events stored verbatim (event name + exact data payload) with ms offset; network chunk boundaries out of scope | Accepted |
| Q4/F4-6 | Serialization | JSONL, fine-grained records (header / request / response / one line per stream event), not one line per exchange | Accepted |
| F7 | Naming / renames | Path derived from test ID by default; explicit name override in test; `retake prune` and `retake mv` | Accepted |
| F8 | Parametrized tests | One file per case, directory per test function; slug + short hash when unsafe/long/colliding; full original test ID stored in header record | Accepted |
| F9 | No-plugin fallback | `_main.take`, scoped per `retake` invocation, replaced (not appended) on each recording run | Accepted (see R3-E) |

## Cassette format — Round 2 (2026-11-30)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| R2-A | Diff readability | Option 1 (fine-grained JSONL records) + `retake diff`; no textconv / PR bot in scope for now | Accepted |
| R2-D | Write model | Append as you go, no in-memory buffering of exchanges (memory bound) | Accepted — follow-ups in R3 |

## Cassette format — Round 3 (2026-11-30)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| R3-A | Full vs delta requests | Full request stored on every turn (self-contained lines; size grows ~quadratically with turns) | Accepted — size limits open (R4) |
| R3-B | Record order | Arrival order accepted; files may differ between identical re-recordings; `retake diff` compares semantically, order-insensitive | Accepted — implies semantic (not byte) reproducibility, confirm in R4 |
| R3-C | Partial writes | Append to `<name>.take.partial`; rename to `.take` on success; previous good cassette survives a crash | Accepted — failed-test policy and cleanup open (R4) |
| R3-D | Redaction vs streaming | Sliding window per content block to catch secrets split across stream events | Accepted — window semantics open (R4) |
| R3-E | `_main.take` subset runs | Replacing is accepted and documented; interactive warning + confirmation at run start; no prompt when headless (no TTY) | Accepted — headless default open (R4) |

## Cassette format — Round 4 (2026-11-30)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| R4-A1/2 | Redaction across stream events | Hold back one event per content block; on a split secret, put the whole placeholder in event N and trim the secret's remainder from N+1. F3 amended: events are verbatim *except* where redaction changed text across event boundaries (split points may then differ from the provider's) | Accepted |
| R4-A3 | Where the window scans | Both decoded text and raw JSON fragments (e.g. `input_json_delta`). Constraint: placeholders must be JSON-string-safe (no quotes/backslashes) | Accepted |
| R4-A4 | Window size / unbounded user patterns | Window = longest possible match across active patterns; user regexes without a computable upper bound are rejected at config load unless they declare `max_len` | Accepted (R5-A) |
| R4-A5 | README promise | "Secrets matching a configured pattern are redacted before any byte is written to disk." | Accepted (R5-A) |
| R4-B | Cassette size | Compression supported optionally | Accepted — trigger, limits, LFS, dedup open (R5-B) |
| R4-C | Reproducibility | Semantic, not byte-identical; CI drift detection via `retake check`, not `git diff --exit-code` | Accepted |
| R4-D | Failed test during recording | Discard the `.partial`; previous cassette (if any) is kept | Accepted — opt-in keep, `_main.take`, cleanup, rename trigger open (R5-C) |
| R4-E | Headless destructive runs | Refuse in headless mode unless `--yes` / `RETAKE_ASSUME_YES=1` | Accepted |

## Cassette format — Round 5 (2026-11-30)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| R5-B | Compression | Explicit CLI flag `--compress zstd`; detection by magic bytes and extension, magic bytes win; no size cap; Git LFS mentioned in docs only; no content dedup (rely on zstd) | Accepted |
| R5-C1 | Intentional failure capture | `--keep-failed` writes cassette with `outcome: failed` in header; replay refuses it unless `--allow-failed` | Accepted |
| R5-C2 | `_main.take` and failing runs | Always kept; wrapped command's exit code recorded in header (`run_exit`); replay warns (not errors) when replaying a cassette from a failed run | Accepted |
| R5-C3 | Leftover `.partial` files | Kept until `retake clean`; `retake init` adds `*.take.partial` to `.gitignore` | Accepted |
| R5-C4 | Finalization trigger | HTTP control endpoint on the proxy, called by the plugin (reconsidered after comparing plugin-side rename, JUnit XML, outcome file) | Accepted — protocol details open (R6) |

## Control endpoint — Round 6 (2026-12-01)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| R6-A | Location | Same port as provider traffic, under `/_retake/v1/` (provider routes already live under Retake-owned prefixes, so no collision; version in path enables downgrade) | Accepted |
| R6-B | Messages | `test/begin` and `test/end` | Accepted — payload open (R7) |
| R6-C | End-of-test race | On `end`, wait until the test has no requests in flight before renaming, with a timeout. Requests arriving after `end` are rejected with an error | Accepted — timeout value/behaviour open (R7) |
| R6-D | Sync vs async | Plugin waits for acknowledgement | Accepted — plugin-side timeout open (R7) |
| R6-E | Version mismatch | `hello` handshake; downgrade on mismatch | Accepted — negotiation rule open (R7) |
| R6-F | Plugin without Retake | No-op with a warning | Accepted — strict opt-in open (R7) |
| R6-G | Trust | Per-run token | Accepted — scope and transport open (R7) |

## Control endpoint — Round 7 (2026-12-01)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| R7-A | `begin` payload | `begin {id, cassette_name?, options?}`; per-request test-ID header still required (parallel workers) | Accepted |
| R7-B | In-flight timeout expiry | Finalize completed exchanges, drop the unfinished one | Accepted |
| R7-C | Late requests | Rejected in both modes with provider-style non-retryable `400` (`retake_test_finished`); listed in run summary; `--fail-on-late-requests` opt-in | Accepted (recommendation, no objection) |
| R7-D | Requests with no test ID while plugin active | Go to `_session.take` (revised in R8-C) | Accepted |
| R7-E | Plugin timeout waiting for `end` ack | Fail the test; plugin timeout must exceed proxy in-flight timeout | Accepted |
| R7-F | Version negotiation | `hello` exchanges supported ranges; highest common version wins; no overlap = hard failure; proxy supports current + previous protocol version | Accepted |
| R7-G | Strict mode | `RETAKE_REQUIRED=1` / `retake.toml` turns the no-wrapper warning into a failure | Accepted |
| R7-H | Token | `RETAKE_TOKEN` env var, `Authorization: Bearer` on `/_retake/*` only; provider routes unauthenticated; token added to redaction list | Accepted |

## Control endpoint — Round 8 (2026-12-01)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| R8-A | Record dropped exchanges in header | No — the drop surfaces on replay as a late request | Accepted |
| R8-B | In-flight timeout | Default 120 s, configurable globally (not per test) | Accepted |
| R8-C | Session-scoped calls with plugin | `_session.take`, replaced each recording run, no prompt | Accepted |
| R8-D | No-wrapper warning frequency | Once per session | Accepted |
| R8-E | Protocol support window | Current + previous version | Accepted |

All control-protocol decisions captured in ADR 0006.

## Prior-art follow-ups from rig-cassette check (2026-12-02)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| P1 | Header recording | Allow-list in both directions, curated per provider, extendable in `retake.toml`; body/value redaction unchanged. Which headers count for *matching* deferred to Identity/matching topic | Accepted → ADR 0005, 0001 |
| P2 | Errors during recording | Account errors refuse the recording; transient errors retried successfully are dropped (listed in summary), otherwise refuse; request errors kept; opt out via `expect_errors` in `begin` / `--allow-errors` for `_main.take` | Accepted → ADR 0003, 0006 |
| P3 | Server-side resources | `resource` records inside the take file (not a separate file); run summary lists leftovers; `retake cleanup` deletes only recorded IDs with the user's credentials, after confirmation (headless needs `--yes`); recordings not refused for leftovers | Accepted → ADR 0001, 0003 (ID semantics in ADR 0007) |
| P3b | Resources from discarded recordings | Appended to `_resource.take` (take format, resource records only), accumulates across runs, gitignored, consumed by `retake cleanup` | Accepted → ADR 0002, 0003 (accumulate + gitignore: confirm) |
| P4 | Time in requests | `recorded_at` in take header; opt-in plugin helper freezes time at it during replay (delivered in `begin` response); matcher ignore rules for the rest (future matching ADR) | Accepted → ADR 0001, 0006 |
| P5 | Unscannable content | Withheld by default: request parts become content hashes (matching still works), response bodies withheld and replay returns `502 retake_withheld`; `--allow-unscanned <media types>` opt-in, listed in take header; README promise gains a second sentence | Accepted → ADR 0005 (media-type details in binary-content ADR) |

## Identity — Round 1 (2026-12-03)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| R3-A (revisited) | Full vs delta requests | Reconsidered with size estimates and a JSON Patch option; full requests kept | Accepted (reconfirmed) → ADR 0001 alternatives updated |
| I1 | Conversation structure | Derived at replay time (history-prefix check for stateless APIs, ID references for stateful ones); nothing extra stored | Accepted — rewrite case open (I5) |
| I2 | Replay selection | Content match against all unused exchanges in the take, ignoring order | Accepted — unused/exhausted/diff-target open (I6–I8) |
| I3 | Identical requests, different responses | Served in recorded order among identical candidates | Accepted |
| I4 | Provider-issued IDs | Returned verbatim on replay; never used to match across take files | Accepted — cross-take references open (I9) |
| I5 | Rewritten history (compaction, context editing) | Derivation starts a new conversation; display-only consequence | Accepted |
| I6 | Unused recorded exchanges at end of replayed test | Test fails | Accepted — shared takes open (I11) |
| I7 | More calls than recorded | Fail ("exhausted: N recorded") | Accepted |
| I8 | Diff target for unmatched request | Unused exchange with longest common message prefix; ties → earliest recorded | Accepted |
| I9 | IDs from `_session.take` referenced by test takes | Treated as a re-record constraint: dependents must be re-recorded together | Accepted — mechanism open (I10) |
| I10 | Enforcing I9 | When `_session.take` has dependents: finalize all takes at end of run (not per test); if any dependent was not re-recorded, rename nothing, fail and list missing tests; `retake finalize` recovers after a crash. Warn/confirm at start of a recording run (headless needs `--yes`) | Accepted |
| I11 | Unused exchanges in shared takes (`_main.take`, `_session.take`) | Warning, not failure; `--fail-on-unused-shared` opt-in for full-suite runs | Accepted |
| H1 | Headers in matching | Transport ignored; API version change = warning + stale; beta flags must match | Accepted |
| H2 | Beta flag comparison | Unordered sets of trimmed values | Accepted |
| H3 | User-added headers | Must declare `match = true/false` when added | Accepted |
| R1 | `resource` records on replay | Informational only; `retake cleanup` ignores replay runs | Accepted |

All Identity decisions captured in ADR 0007.

## Matcher ignore rules — Round 1 (2026-12-03)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| M1 | What a rule does | Mostly normalization (regex replacement within values before comparing) | Accepted — whether "drop field" exists, see N1 |
| M2 | Rule locations | Normalized-model selectors as the main form, raw-body paths as an escape hatch | Accepted |
| M3 | Where rules live | `retake.toml` only (no per-test or per-take rules) | Accepted — scoping within the file, see N2 |
| M4 | Built-in normalizers | On by default, customizable | Accepted — which ones and where, see N3 |
| N1 | Dropping fields | No separate mechanism: dropping = normalizing the whole value to a constant | Accepted |
| N2 | Scoping in `retake.toml` | Optional `tests` filter (glob on test IDs) per rule; default all tests | Accepted |
| N3 | Built-ins | `uuid` on everywhere; `iso-timestamp` on except in user messages; `temp-path` on everywhere; `iso-date` and `unix-timestamp` off by default | Accepted |
| N4 | Placeholders | Numbered by first appearance, counted per request (`<UUID_1>`, `<UUID_2>`; repeats reuse the number) | Accepted |
| N5 | Regex dialect | Rust `regex` syntax: linear-time guarantee, no look-around or backreferences; documented | Accepted |
| G1 | Visibility of rule-dependent matches | Run summary counts exact vs rule-dependent matches per rule; `--verbose` shows each raw difference a rule hid | Accepted |
| G2 | Rules that never fire | No warning | Accepted |
| G3 | Rules collapsing different recordings | Error at take load when normalization makes requests with different raw bodies and different responses identical; names rule and exchanges | Accepted |
| G4 | Symmetry | Rules applied to recorded and incoming requests alike; numbering computed per request on each side | Accepted |
| G5 | `retake diff` presentation | Normalized values only; differences hidden by rules are not shown (replay `--verbose` from G1 still reveals them) | Accepted |
| S1 | Unordered arrays | `unordered = [...]` rule type; `tool_definitions` unordered by default | Accepted |
| S2 | Embedded JSON | Strings in `tool_results` that parse as JSON object/array compared canonically, on by default | Accepted |
| S3 | Line endings | CRLF → LF everywhere, on by default; other whitespace exact | Accepted |
| S4 | Numeric tolerance | Opt-in per rule, JSON numbers only, never default | Accepted |
| F1 | Overlapping rules | Single pass, leftmost-longest match; ties: user over built-in, then file order | Accepted → ADR 0008 |
| F2 | Placeholder numbering | Five-step pipeline (structural, replace, sort by kind, number in canonical JSON order, compare) | Accepted → ADR 0008 |

All matcher decisions captured in ADR 0008.

## Walking skeleton slice 1 review (2026-12-04)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| W1 | Where `run_exit` lives | `footer` record as the last line (no full-file rewrite at finish); a take without a footer is incomplete | Accepted → ADR 0001, 0002 |
| W2 | SIGINT | Forward SIGINT to the wrapped command only when `retake` is not in the terminal's foreground process group (or has no terminal); SIGTERM/SIGHUP always forwarded | Accepted |
| W3 | Placeholder API key on replay | Keep: replay sets a placeholder `ANTHROPIC_API_KEY` when unset | Accepted |
| W4 | Exit code for unmatched/exhausted requests | Per ADR 0007 #7-#8: `retake` exits 1 even when the command exited 0; summary says why | Accepted |
| W5 | Number comparison | Exact number text (`1.0` != `1`) | Accepted |
| W6 | Record destination | Defaults to the `ANTHROPIC_BASE_URL` retake was started with, else <https://api.anthropic.com>; override `--record-anthropic-url` / `RETAKE_RECORD_ANTHROPIC_URL`; record summary prints the destination | Accepted |
| W7 | Other defaults | `--takes-dir tests/takes` (`RETAKE_TAKES_DIR`), 10 s in-flight grace after the command exits, `test_id: "_main"` | Accepted |
| W8 | Take without a footer | Replay fails with a clear message (re-record or repair), not a warning | Accepted → ADR 0001 |

## Streaming slice review (2026-12-04)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| S2-1 | Stream completion marker | `stream_end` record with `outcome: complete | upstream_error | client_closed`; streamed `response` carries `"stream": true`; streams without `stream_end` are not replayed (warning) | Accepted → ADR 0001, 0004 |
| S2-2 | Interrupted streams | `client_closed` kept and reproduced on replay; `upstream_error` treated as a transient error (ADR 0003 #4): dropped if retried successfully, otherwise the recording is refused unless `expect_errors` / `--allow-errors` | Accepted → ADR 0003, 0004 |
| S2-3 | Dropped exchanges' lines | Stay in the file, ignored by readers; no rewrite at finalization | Accepted → ADR 0006 |
| S2-4 | Format version | Stays 1 until the first release; versioning policy decided before v0.1 | Accepted |
| S2-5 | SSE `id` field | Stored; `retry:` and comments not stored | Accepted → ADR 0004 |
| S2-6 | Superseded transient errors | Marked with a `dropped` record (`exchange`, `retried_by`) instead of held in memory | Accepted → ADR 0001, 0003 |
| E1 | Failed connection to the provider while recording | A transient error (ADR 0003 #4): ignored if the same request is then retried successfully, otherwise the recording is refused and the previous take kept | Accepted → ADR 0003 |
| P1 | Outcome of a per-test take | In the footer (`"outcome"`), not the header; per-test takes carry no `run_exit` | Accepted → ADR 0003 |
| P2 | Hello reply, outcome mapping, in-flight timeout | Hello adds `mode` and `inflight_timeout_ms`; skipped → passed, xfail → failed; a timed-out in-flight exchange is dropped without failing the test | Accepted → ADR 0006 |
| P3 | Test-ID header | `X-Retake-Test`, final; percent-encoded UTF-8; never forwarded | Accepted → ADR 0006 |
| P4 | Replay with no takes at all | Fails up front (exit 2); with some takes present, a missing `_main.take` is reported after the command | Accepted |
| P5 | Passing test with no requests while recording | Its previous take is deleted | Accepted → ADR 0003 |
| P6 | `_session.take` dependents (ADR 0007 #12) and reruns | Deferred: dependents before v0.1; reruns (second `begin` replacing the first) later | Accepted |
| P7 | Skipped tests | A third outcome, `skipped` (replaces skipped → passed from P2): recording discards what it recorded and keeps the previous take; replay skips the unused-exchanges check; xfail stays `failed` | Accepted → ADR 0003, 0006 |
| X1 | Stream hold-back for redaction | Hold events until the window is covered or the block ends (one event is not enough for token-sized deltas); client never delayed; PEM window ~6 KiB accepted | Accepted → ADR 0005 |
| X2 | Unscanned parts | Header lists the allowed media types, footer lists the parts stored unscanned | Accepted → ADR 0005 |
| X3 | Replaying a withheld response | 502 `retake_withheld` and the run fails (exit 1) | Accepted → ADR 0005 |
| X4 | Headers added in retake.toml | Scanned by patterns, not force-redacted | Accepted → ADR 0007 |
| X5 | Placeholders vs real secrets on replay | Incoming request redacted by the same policy, then per-request renumbering (ADR 0008) | Accepted → ADR 0007 |
| N1 | Normalization details left open by ADR 0008 | JSON Pointer raw paths with `*`; `[match.builtins]` re-scoping; `except`; absolute tolerance; rules on body values only; `tests`-scoped rules skip `_main`/`_session`; guard compares status and body | Accepted → ADR 0008 |
| N2 | Embedded JSON in tool results | Parsed into the request tree (rules and tolerance see its values), replacing "regex rules run on the canonical string" | Accepted → ADR 0008 #11 |
| N3 | Redaction in rule counts | Not counted in the "with rules" summary | Accepted → ADR 0008 #17 |
| N4 | Guard and redaction | Redaction never triggers the guard; requests differing only by secret are identical requests, served in recorded order | Accepted → ADR 0008 #16 |
| D1 | 5xx classification | Every 5xx is transient (was 500 and 529 only) | Accepted → ADR 0003 #4 |
| D2 | Compressed error responses | Not classified; left to the binary-content ADR | Accepted → ADR 0003 #4 |
| D3 | When refusal is decided | At the end of the run or test; the run is never stopped early | Accepted → ADR 0003 #4 |
| D4 | Refused .partial files | Kept for debugging until `retake clean`, except when the final redaction scan found a secret | Accepted → ADR 0003 #4 |

## Binary content — Round 1 (2026-12-05)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| B1 | Binary parts whose bytes change between runs | Exact hash by default; a rule can relax chosen locations to "any content of a matching media type" | Accepted → ADR 0009 |
| B2 | Storing opted-in binaries | Content-addressed blob files referenced by hash, not inline base64 | Accepted → ADR 0009 |
| B3 | Base64 payloads that are text | Decode text-like media types, scan and redact them; images and PDFs never decoded | Accepted → ADR 0009 |
| B4 | Binary responses | Withheld unless `--allow-unscanned`, then stored as blobs; no stand-in content | Accepted → ADR 0009 |
| B5 | Multipart uploads | Parsed: text fields as text, file parts as binary parts, boundary ignored | Accepted → ADR 0009 |
| B6 | Compressed responses | Decompressed (gzip, br, zstd) while recording, then classified, redacted and stored decoded | Accepted → ADR 0009 |
| B7 | Blob location | One shared `_blobs/` at the takes directory root | Accepted → ADR 0009 |
| B8 | Blob integrity | Verified when a take loads; missing or changed blob refuses it (exit 2) | Accepted → ADR 0009 |
| B9 | Relaxed binary rule syntax | `media` + `match = "any"` on `[[match.rules]]`, sharing `select`, `tests`, `except` | Accepted → ADR 0009 |
| B10 | Storing decoded text payloads | Readable text with a marker; re-encoded for replay and matching | Accepted → ADR 0009 |
| S6-1 | Shared take finalized after a crash | Footer `"run_exit": null`; replay warns as for a non-zero exit | Accepted → ADR 0002 |
| S6-2 | Dependents: ID shape, "re-recorded", finalize scope, crash limit | As implemented in slice 6 (prefixed provider IDs or UUIDs; re-recorded = new `.partial` this run, incl. --keep-failed; finalize also without dependents; pending removal lost on crash, accepted) | Accepted → ADR 0007 #12 |

## Metadata and staleness — Round 1 (2026-12-05)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| M1 | What a take records | Retake version only (plus what exchanges already hold); no SDK, git, host, user or OS | Accepted → ADR 0010 |
| M2 | Header or footer | Retake version in the header | Accepted → ADR 0010 |
| M3 | What makes a take stale | API version header differs, or recorded by an older minor (pre-1.0) / major Retake; never age | Accepted → ADR 0010 |
| M4 | Does staleness fail | Warning; `--fail-on-stale` / `RETAKE_FAIL_ON_STALE` makes it fail | Accepted → ADR 0010 |
| M5 | `retake check` | Static: parse, footer, blobs, guard, redaction re-scan, stray `.partial`, failed/unfinished runs, staleness | Accepted → ADR 0010 |
| M6 | Viewing metadata | `retake ls` with `--json` | Accepted → ADR 0010 |
| F1 | Version staleness rule | Older minor before 1.0, older major from 1.0; patches never | Accepted → ADR 0010 |
| F2 | Models in metadata | Not stored; read from exchanges | Accepted → ADR 0010 |
| F3 | Drift detection | Planned follow-up after v0.1 work (owner: follow up soon); ADR 0003 #8 amended | Accepted → ADR 0010 |

## Format versioning — Round 1 (2026-12-05)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| V1 | What the format number promises | One integer, raised only for breaking changes | Accepted → ADR 0011 |
| V2 | Unknown content | Unknown fields ignored; unknown record types refused, so new record types bump the format | Accepted → ADR 0011 |
| V3 | Older formats | Read current and previous (with a warning); `retake upgrade` rewrites | Accepted → ADR 0011 |
| V4 | Newer formats | Refused with a message naming both versions | Accepted → ADR 0011 |
| V5 | When the format may change | Any minor release before 1.0 (with read support and upgrade); only majors from 1.0 | Accepted → ADR 0011 |
| V6 | Other surfaces | `retake.toml` unversioned; `--json` output carries `"version": 1`; protocol per ADR 0006 | Accepted → ADR 0011 |

## JSON Schema — Round 1 (2026-12-05)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| J1 | Purpose | A contract: `retake check` validates takes; other tools may rely on it | Accepted → ADR 0012 |
| J2 | Source | Hand-written, tested against everything Retake writes in its test suite | Accepted → ADR 0012 |
| J3 | Publication | `schema/` in the repo with stable `$id`s; takes carry no `$schema` | Accepted → ADR 0012 |
| J4 | Strictness | Extra fields allowed; unknown record types rejected (matches ADR 0011) | Accepted → ADR 0012 |
| J5 | Scope | Takes, `retake.toml`, and `check`/`ls` JSON output | Accepted → ADR 0012 |

## Check and ls slice review (2026-12-05)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| C1 | API-version staleness in `check` | Replay only; `check` reports Retake-version staleness | Accepted → ADR 0007 #14, 0010 #6 |
| C2 | Unknown record type in `check` | An error finding (exit 1), not a load refusal (exit 2) | Accepted → ADR 0010 #6 |
| C3 | Ordering rules | `check` enforces response-after-request and existing `dropped` references | Accepted → ADR 0012 #5 |
| C4 | `resource` records | Stay in format 1; implemented before v0.1 | Accepted |
| C5 | `ls` with unreadable takes | Lists them and exits 1 | Accepted → ADR 0010 #7 |
| C6 | `.partial` files in `check` | Reported, not scanned for secrets | Accepted → ADR 0010 #6 |

## Binary content slice review (2026-12-05)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| BC1 | What a binary part's hash covers | The decoded bytes, not the base64 text | Accepted → ADR 0009 #1 |
| BC2 | Matching decoded text | Compared decoded (rules and redaction apply); re-encoded only on replay | Accepted → ADR 0009 #7 |
| BC3 | Multipart on replay | Stored as `body_multipart`; no body rebuild needed | Accepted → ADR 0009 #11 |
| BC4 | Blobs and `mv`/`prune` | Shared `_blobs/` needs no changes on move; `clean` removes unreferenced blobs | Accepted → ADR 0009 #4 |
| BC5 | Base64 in streamed events | Withheld unless opted in, then blobs, as in other responses | Accepted → ADR 0009 #9 |
| BC6 | Media rule ranges | Any type in the written range matches (`image/*` covers png and jpeg) | Accepted |
| BC7 | `.gitattributes` for blobs | `retake init` marks `_blobs/` files as binary | Accepted → ADR 0009 #4 |
| R1 | Command deleting leftover provider resources | `retake reap` (was `retake cleanup`), kept distinct from `retake clean`, which only deletes local files; `clean --all` / `--provider` rejected | Accepted → ADR 0002, 0003, 0007 |

## Release planning — Round 1 (2026-12-05)

Planning only: nothing is published until the owner says so.

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| P1 | Getting the binary | GitHub Releases (cargo-dist, shell installer, Homebrew tap) + PyPI wheel bundling the binary (maturin) that `pytest-retake` depends on + `cargo install` | Accepted → ADR 0013 |
| P2 | Platforms | macOS (arm64, x86_64), Linux (x86_64, arm64, musl); Windows later | Accepted → ADR 0013 |
| P3 | Versions | One shared number for Retake and pytest-retake, starting 0.1.0 | Accepted → ADR 0013 |
| P4 | Docs and schema host | mdBook on GitHub Pages; schemas at stable URLs there; README shortened | Accepted → ADR 0013 |
| P5 | Release process | Tag-triggered CI, trusted publishing (no tokens), CHANGELOG release notes | Accepted → ADR 0013 |
| P6 | Before going public | History secret scan, SECURITY.md, CONTRIBUTING.md, MSRV, CI green; then public on the owner's word | Accepted → ADR 0013 |
| P7 | Rust versions in CI | Test both the MSRV and latest stable | Accepted → ADR 0013 |

## Resource records slice review (2026-12-05)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| RR1 | What feeds `_resource.take` | Also replaced or removed takes and `.partial` files deleted by `clean` | Accepted → ADR 0002 #8, 0003 #9 |
| RR2 | Where reaped status lives | Only in `_resource.take`; committed takes never modified | Accepted → ADR 0002 #8 |
| RR3 | Created and deleted | Separate records with `action` (append-only) | Accepted → ADR 0001 |
| RR4 | Batch still cancelling | `reap` exits 1 and says to run again later | Accepted → ADR 0003 #9 |
| RR5 | Reap credentials | `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN`; no CLI profiles | Accepted → ADR 0003 #9 |
| RR6 | Resource kinds in v0.1 | Files and message batches; others documented as not tracked | Accepted → ADR 0003 #9 |

## Drift detection — Round 1 (2026-12-05)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| DR1 | Commands | `retake diff <a> <b>` plus `retake drift -- <cmd>`; `check` stays static | Accepted → ADR 0014 |
| DR2 | What counts as drift | Structural (tool calls, stop reasons, exchange count, errors, outcomes); text listed, counted only with `--text` | Accepted → ADR 0014 |
| DR3 | Test outcomes | Reported first, per test | Accepted → ADR 0014 |
| DR4 | Randomness | One run by default; `--runs N` reports frequencies | Accepted → ADR 0014 |
| DR5 | Output and failing | Text, `--json`, `--markdown`; exit 1 on drift, `--report-only`; fresh takes kept, never committed by Retake | Accepted → ADR 0014 |
| DR6 | Cost and side effects | `--max-requests N` cap; leftovers reported, `--reap` deletes them | Accepted → ADR 0014 |

## In-band stream errors (2026-12-06)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| IE1 | `error` events in a `200` stream | Classified by error type: `overloaded_error`, `api_error`, `rate_limit_error` and unlisted types transient; `authentication_error`, `permission_error`, `billing_error` account; `invalid_request_error`, `not_found_error`, `request_too_large` kept | Accepted → ADR 0003 #4 |
| IE2 | An error event, then the client closes | The error event decides the class | Accepted → ADR 0003 #4 |
| IE3 | Take format | Unchanged: the class is derived from the recorded events; `stream_end` outcomes keep their meaning | Accepted → ADR 0003 #4, 0004 #5 |
| IE4 | Opting out | `expect_errors` accepts error type names as well as statuses, e.g. `[529, "overloaded_error"]`; without a plugin, `--allow-errors` | Accepted → ADR 0003 #4, 0006 #7 |
| IE5 | Existing takes | `retake check` warns (never errors) on in-band transient or account errors; `retake show` marks error events | Accepted |

## ADR follow-ups after 0.1.0 (2026-12-06)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| AF1 | Compatible additions to JSON contracts | Within a contract version (`check-v1`, `ls-v1`, ...), new enum values and new optional fields are compatible; consumers must ignore unknown values; removing or renaming needs a new version | Accepted → ADR 0011 #8 |
| AF2 | Error types in non-streamed error bodies | One classification for streamed and non-streamed responses: a non-streamed error response's JSON `error.type` is classified with the in-stream table; message text is never matched | Accepted → ADR 0003 #4 |
| AF3 | Status class and error type class | Combined by severity (account > transient > kept > success); a body can only make the class stricter: `401` with `invalid_request_error` stays account, `400` with `billing_error` is account, `400` with `overloaded_error` is transient | Accepted → ADR 0003 #4 |
| AF4 | Error type names in `expect_errors` | Match the error however it arrives, in a stream or in a non-streamed body: `"overloaded_error"` keeps a `529` with that type, `"billing_error"` a `400` or `402` billing error | Accepted → ADR 0003 #4, 0006 #7 |
| AF5 | `retake show` | Read-only and offline; built from the stored records; view model apart from renderers (`--html` later); takes named by file, path, or test ID; no `--json`; elision only in renderers, announced, undone by `--full`; take strings escaped | Accepted → ADR 0015 |
| AF6 | Accepted items not built in 0.1.0 | A per-item note, *Not yet implemented*, with the same wording everywhere; the ADRs stay Accepted | Accepted → ADRs 0001, 0002, 0006, 0007, 0008, 0014 |
| AF7 | Case-insensitive name collisions | The second test is refused in the run (`retake_name_collision`) instead of slug + hash; names stay a pure function of the test ID | Accepted → ADR 0002 #2 |
| AF8 | Waiting after the wrapped command exits | A fixed 10 s shutdown grace, not `--inflight-timeout`; stopping also waits for stream recorders within it | Accepted → ADR 0003 #6, 0006 #11 |
| AF9 | Homebrew | The formula is attached to the GitHub Release; no tap | Accepted → ADR 0013 #1 |

## Partial recording runs (2026-12-07)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| PR1 | `_session.take` in a run with no requests outside tests | Kept, and the summary says so, instead of replaced by nothing (deleted). A subset run (`pytest -k`) that skips the session fixtures used to delete it silently, breaking the replay of the tests that use them; with dependents, it made every such run fail. A stale `_session.take` only warns on replay (I11) | Accepted → ADR 0006 #15, 0002 #7, 0007 #12 |

## Errors kept on purpose (2026-12-07)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| KE1 | Telling `retake check` which errors were kept on purpose | The footer's optional `kept_errors` lists the exchanges whose account or transient errors `expect_errors` or `--allow-errors` kept; `check` skips them in `error_event` and `error_body`. Additive, so the format stays 1 (ADR 0011 #1). Exchanges, not the test's `expect_errors`, so `--allow-errors` and expected errors read the same way and a take records what happened, not the options. Takes without the field keep warning | Accepted → ADR 0001 #4, 0003 #4 |

## Proxy limits (2026-12-08)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| PL1 | Decoded size of a compressed response | At most 64 MiB per body; past that, decoding fails as for a corrupt body: a whole body is withheld and passed on as sent, a stream is cut off as `upstream_error` | Accepted → ADR 0009 #10 |
| PL2 | Size of one streamed event | At most 16 MiB held while parsing; a longer event cuts the stream off as `upstream_error` for the client and the take | Accepted → ADR 0004 #1, #5 |
| PL3 | Several `content-encoding` lines | Read together as one list of layered encodings, which are not decoded: the body is withheld, the stream is not recorded | Accepted → ADR 0009 #10, 0005 #9 |

## Untrusted take files (2026-12-08)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| UT1 | Symbolic links in a takes directory | Takes, `.partial` files, blobs and `_resource.take` that are links are refused; temporary copies are created only where nothing exists. A committed link must not redirect a write or make a read endless | Accepted → ADR 0003 item 10 |
| UT2 | Saving resources fails | Nothing that names them is removed: a discarded recording keeps its `.partial` (marked refused), a take is not replaced, and the command fails | Accepted → ADR 0003 item 9 |
| UT3 | A failure while sealing | Footer write, flush, sync or final-scan reread failing refuses the recording like any failed write; the kept `.partial` has no footer | Accepted → ADR 0003 item 4 |
| UT4 | Blob reads on load | Read at most size + 1; each distinct blob verified once and shared; references may stand for at most 1 GiB per take | Accepted → ADR 0009 item 5 |
| UT5 | Schema checks in release builds | Full record validation stays debug-only (cost); safety constraints (non-empty resource `provider`, `kind`, `id`) are checked in every build, on write and read | Accepted → ADR 0012 item 4 |

## Matcher and control hardening (2026-12-08)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| MC1 | Depth of embedded JSON | Parsed at most 4 strings deep, and only while the body stays within 128 nested arrays and objects (`serde_json`'s limit for a body); deeper strings compare as text. Unbounded, nesting JSON in strings overflowed the stack and aborted replay | Accepted → ADR 0008 #11 |
| MC2 | Shared or per-test take | Decided by how the run opened the take, not its header; the running test ID selects `tests`-scoped rules. A header of the other kind is refused (replay) or reported (`retake check`, for `_main.take` and `_session.take`); a test take recorded under another test ID is replayed with a warning, since an explicit take name can carry a take across a rename | Accepted → ADR 0007 #9, 0008 |
| MC3 | Literal placeholder and delimiter text | Escaped: step 2 escapes the pipeline's private-use delimiters found in a request, step 4 marks the placeholders it writes; diffs show them plainly | Accepted → ADR 0008 #15 |
| MC4 | Short `resource` IDs | IDs under 8 characters do not make dependents; an empty ID matched every request | Accepted → ADR 0007 #12 |
| MC5 | `--inflight-timeout` bound | At most a day (86400 s); `hello`'s `inflight_timeout_ms` saturates instead of wrapping | Accepted → ADR 0006 #11 |
| MC6 | An `end` cut off by the proxy stopping | Reported as unfinished and fails the run, like a test that never ended | Accepted → ADR 0006 #11 |

## Escaping take strings everywhere (2026-12-08)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| ES1 | Which characters from a take are escaped | C0, DEL and C1 as before, plus invisible format characters (bidi controls, zero-width characters, invisible operators, BOM, soft hyphen, interlinear annotation, tags) as `\u{…}`; joiners in emoji are escaped too, since the point is to show what is there | Accepted → ADR 0015 #7 |
| ES2 | Where escaping applies | Every human-readable output of every command, not only `show` and `ls`: a message escapes the take values it quotes on one line where it is built; `check` findings and the error ending a command are escaped whole again as printed, keeping their own line breaks. `--json` keeps raw values. Single-line values in `show` (test ID, model, path, IDs, names) no longer keep newline and tab | Accepted → ADR 0015 #7 |

## Redaction through escapes and numbers (2026-12-08)

| # | Topic | Decision | Status |
|---|-------|----------|--------|
| RE1 | Keys after a JSON escape letter | Every scan also reads a same-length copy of the text with each JSON escape replaced by spaces; matches of both are redacted. The `n` of `\n` cancelled the built-ins' leading `\b`, so a key after it in a streamed tool call or an NDJSON body was written in clear and the final scan missed it too. In raw fragments, matches widen to whole escapes and an escape split between deltas moves whole into the later one. Decoding escapes instead was not chosen: offsets would no longer map back onto the raw text | Accepted → ADR 0005 #3, #5 |
| RE2 | Secrets in JSON numbers | A number whose exact text contains a match is stored as a string holding the placeholder; matching treats incoming numbers the same way. Failing the recording instead would make agents that send numbers matching a user pattern (account IDs) unrecordable | Accepted → ADR 0005 #3 |
| RE3 | Printed URLs with `/`, `?` or `#` in the password | Userinfo is everything from `//` to the last `@` before whitespace; a path or query holding `@` is dropped up to it too, which only prints less | Accepted → ADR 0005 #10 |
