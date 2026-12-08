# Changelog

All notable changes to this project are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html) (before 1.0, minor releases may
contain breaking changes; see [ADR 0011](docs/adr/0011-format-versioning.md) for the take
format's own versioning). Retake and `pytest-retake` share version numbers.

## [Unreleased]

### Added

- `retake show` prints a take readably: when and by which Retake it was recorded, how its
  run ended, and whether it is stale, then each exchange as a conversation (system
  prompt, new turns, the reply's text, tool calls, thinking, stop reason, and usage).
  Streams are assembled from their events, with how they ended; blobs are shown as
  references, never their content. Takes are named by file, path, or test ID; `--full`
  cuts nothing, and `--exchange N` shows one exchange.

### Changed

- `pytest-retake` and `retake-cli` require Python 3.10 or later. Python 3.9 reached its
  end of life in October 2025, and the patched versions of pytest and anyio no longer
  support it.
- An `error` event in the middle of a stream (such as the provider's `overloaded_error`
  in a `200` response) now counts as an error of its type while recording, instead of a
  success. Overloads, API errors, rate limits, and unknown error types are dropped when
  the same request is retried successfully, and otherwise refuse the recording;
  authentication, permission, and billing errors refuse it; request errors are kept. A
  recording that used to be kept may now be refused. To keep such errors, list their
  types in a test's `expect_errors` (for example `expect_errors=[529, "overloaded_error"]`
  with `pytest-retake`), or pass `--allow-errors`. `retake check` warns about existing
  takes that hold such an event, and `retake show` says how each is treated.
- The same error types now count in the JSON body of an error response that is not
  streamed (its `error.type`), combined with the status: the stricter of the two decides,
  so a body can make an error stricter, never milder. A `400` with `billing_error` (a
  credit balance too low) now refuses the recording like a `402`, and a `400` with
  `overloaded_error` is transient; a `401` stays an account error whatever its body. A
  body that is not JSON, or names no type, is classified by its status as before. Error
  type names in `expect_errors` match these errors too: `"billing_error"` keeps a `400`
  or `402` billing error, and a status still keeps every error of that status
  (`[400]` keeps a `400` with `billing_error`). `retake check` warns (`error_body`) about
  existing takes holding such a response that recording now refuses or drops, and
  `retake show` says how each error response is classified.
- A take's footer lists the exchanges whose account or transient errors were kept on
  purpose, with `expect_errors` or `--allow-errors` (`kept_errors`, an optional field; the
  take format stays 1). `retake check` no longer warns (`error_event`, `error_body`) about
  those errors, which it did even though the test had kept them deliberately. Takes
  recorded before this change keep warning until they are re-recorded.
- How a stream ended is combined with its status the same way: the stricter decides. A
  `401`, `402`, or `403` streamed response that the provider cut off is now an account
  error, not a transient one.

### Fixed

- A response compressed despite `accept-encoding: identity` could decode without limit:
  a few hundred kilobytes of gzip became hundreds of megabytes in memory while
  recording. A body now decodes to at most 64 MiB: past that, a body that is not streamed
  is withheld from the take and passed to the client as sent, and a stream is cut off as
  an upstream error. A streamed event longer than 16 MiB cuts its stream off the same
  way, where it used to be held in memory however long it grew.
- A response with several `content-encoding` header lines (such as `gzip` twice, or
  `identity` then `gzip`) was read by its first line only: one layer was decoded and the
  header dropped, so a body still compressed could be stored as a blob with
  `--allow-unscanned`, and a compressed stream could be recorded as plain text or
  passed to the client without its `content-encoding`. The lines are now read together,
  as layered encodings, which Retake does not decode: the body is withheld, the stream
  is not recorded, and the client gets either as sent.
- Retake no longer follows symbolic links in a takes directory. A take, `.partial`
  file, blob or `_resource.take` that is a link is refused, and temporary copies
  (`.completing`, `.refusing`, `.rewriting`, blob temporaries) are created only where
  nothing exists, so a link committed to a repository can no longer make `retake
  finalize`, `retake clean`, `retake reap` or a recording overwrite a file elsewhere,
  or make `retake check` read `/dev/zero` until memory runs out. Blobs are read no
  further than their recorded size.
- Recordings writing the same blob from several threads no longer fail with "No such
  file or directory".
- A recording whose footer cannot be written (or whose `.partial` cannot be reread for
  the final scan) is now refused and its `.partial` marked as such, instead of being
  left looking like a crash's leftover that `retake finalize` would complete.
- When the resources of a discarded recording, or of a take being replaced, cannot be
  saved to `_resource.take`, the `.partial` (marked refused) or the old take is now
  kept, so `retake reap` can still find them. Records appended to `_resource.take`
  after an interrupted write no longer join the torn line and get lost.
- Loading a take reads and verifies each blob once and shares its content between the
  responses that use it; a take whose blob references would stand for more than 1 GiB
  in total is refused.
- Resource records with an empty `provider`, `kind` or `id` are refused when a take is
  read or written in release builds too, as the take schema requires; `retake reap`
  skips them.
- A take whose tool result nested JSON inside strings many levels deep made replay (and
  `retake check`) overflow the stack and abort. Embedded JSON is now parsed at most 4
  strings deep and within 128 nested arrays and objects; deeper strings compare as text.
- Replay decided whether a take was shared, and which `tests`-scoped rules applied, from
  the take's own header. A test's take whose header said `_session` let the test pass
  with recorded calls it never made. The take the run opened now decides; a take whose
  header says it is the other kind is refused, and `retake check` reports a `_main.take`
  or `_session.take` whose header names something else. A test's take recorded under
  another test ID is replayed with a warning.
- Text in a request that looked like a placeholder (`delete <UUID_1>`) matched a recorded
  request with a real UUID there, and private-use characters U+E000 to U+E006 in a
  request could act as the matcher's internal markers (for example, a numeric tolerance
  no rule configured). Both are now compared as plain text.
- A `resource` record with an empty or very short ID made every test take a dependent of
  `_session.take`. IDs under 8 characters are now ignored.
- `--inflight-timeout` accepted any number of seconds, and a huge value wrapped around in
  `hello`'s `inflight_timeout_ms`, so the plugin timed out `test/end` almost at once. It is
  now at most 86400 (a day).
- A test whose `test/end` was still waiting for its requests when the run stopped had no
  result and was not reported. It is now listed as unfinished and fails the run.
- Strings from a take reached the terminal unescaped outside `retake show` and `retake
  ls`: `retake check` printed a take's file name, its `retake_version` (in the stale
  warning) and a refused recording's reason as they were, so a take could set the
  terminal's title or clear its screen. So did `retake show`'s "cannot read" errors, the
  resource list `retake reap` prints before asking to delete, `retake finalize`, stale
  warnings in `retake replay`, the dependents listed by `retake record`, and the
  matcher's mismatch, staleness and normalization-guard messages. All of them now escape
  what they quote from a take (`--json` output is unchanged).
- Escaping now also covers invisible characters that reorder or hide text: bidirectional
  overrides and isolates (such as U+202E), zero-width characters, and tags, shown as
  `\u{202e}`.
- `retake show` kept newlines and tabs in values meant for one line (test ID, model,
  path, IDs, tool names), so a take could forge lines of the header, such as a `result
  passed` line. They are now escaped as `\x0a`; text shown over several lines keeps
  them.
- `retake show --full` still cut a single-line text part of a multipart request after
  200 characters.
- A GitHub, AWS, Slack or Google key right after a JSON escape such as `\n` (for example
  in a streamed tool call's input, or in a non-JSON body such as NDJSON) was written to
  the take in clear, and the final scan missed it too: the escape's letter hid the start
  of the key. Text is now also scanned with JSON escapes read as spaces. A redaction
  that fell right after a backslash ending one tool-call delta no longer breaks the
  reassembled JSON.
- JSON numbers were never redacted, so a body such as `{"acct": 123456789012}` was stored
  as is even when a redact pattern matched the number. A number that contains a match is
  now stored as a string with the placeholder in it, and still matches on replay.
- A proxy URL whose password contains `/`, `?` or `#` (`https://bob:abc/def@gw.example.com`)
  was printed with the password. Everything up to the URL's last `@` is now left out.
- A `retake.toml` redact pattern that matches an empty string only in context, such as
  `regex = '\b'` or `'^'`, was accepted, and the proxy then hung on the first request
  that contained a word. Such a pattern is now refused when the file loads, like one
  that matches the empty string on its own.
- `retake clean` said there were no leftover `.partial` files and then removed some when
  the only leftovers were temporary copies (`.take.partial.refusing`,
  `.take.partial.completing`). It now says there are none only when there are none.
- Recording only some tests (e.g. `pytest -k`) deleted `_session.take` when none of them
  used the session fixtures, without saying so, and the tests that did use them then
  failed on replay with "no take recorded for `_session`". When tests depended on IDs
  from `_session.take`, every such run failed instead, asking for those tests to be
  re-recorded. A recording run that makes no requests outside tests now keeps
  `_session.take` and says so, and finalizes without re-recording its dependents. To drop
  a `_session.take` that is no longer used, delete it.
- A stream that was interrupted (cut off by the provider, or closed by the client) could
  lose its last events: the client saw the connection break before they arrived. This
  happened on replay, and when passing a provider's cut-off stream through while
  recording, mostly with clients slower to read than Retake was to send. The client now
  always gets every event before the connection breaks.
- When a client closed a stream while recording, the take could miss its last events,
  although the client had received them, or say the client closed a stream that the
  provider had ended. When the wrapped command exited right after closing it, the take
  could also lose the whole stream. It happened rarely, on busy machines; replaying such
  a take broke off early or found no recorded response. The take now has every event
  the client received.
- When two secret patterns matched overlapping text, only the earlier match was redacted,
  so the rest of a longer secret was written to the take in clear, and the final scan did
  not catch it. This happened with a user pattern that ends inside a known key format
  (such as `Bearer …` before an Anthropic key), and with two known formats that run
  together (such as a Slack token followed by a GitHub token). The whole overlapping
  stretch is now one placeholder, in requests, responses, and streams. Re-record takes
  that hold such a leftover: they contain part of a secret, and their requests no longer
  match on replay.
- `retake record` followed redirects from the provider, sending the API key and the
  request body to the redirect's destination and recording the response from there. The
  redirect now goes to the client as the provider sent it, and the take records it.
  `retake reap` no longer follows redirects either.
- A username or password in `--record-anthropic-url` (or `ANTHROPIC_BASE_URL`), and a
  key in a request's query, were printed when Retake started, in its summary, and when
  the provider could not be reached, and were sent to the client in the error response.
  They are now left out or redacted. `retake reap` no longer shows them either.
- The run's `RETAKE_TOKEN` now comes from the operating system's secure random number
  generator, and is checked in constant time.
- Retake read a control call's whole body before checking its token, so any local
  process could make it hold an arbitrarily large body in memory. The token is now
  checked first, and control call bodies are limited to 1 MiB. Requests to the provider
  have no limit, as before.
- With pytest-retake, a request from work that outlived its test (an asyncio task, a
  thread, or a thread-pool job the test started) was recorded into the take of the test
  running at the time, or into `_session.take` between tests. It now keeps the ID of
  the test that started it, so Retake rejects it as a late request and lists it at the
  end of the run (`--fail-on-late-requests` fails the run). Threads and thread-pool jobs
  started during a test act for that test; work started outside tests still follows the
  test that is running.
- `retake show` and `retake ls` wrote control characters from a take to the terminal as
  they were, so a take could change the terminal's title, clear its screen, or add links.
  They are now shown escaped, as `\x1b`.
- A write that failed while recording (a full disk, or a `_blobs/` directory that could
  not be written) no longer replaces the previous take with an incomplete, or even
  unreadable, one. The recording is refused like one with account errors: the previous
  take stays, the new one is kept as a `.partial` file for debugging, the test fails, and
  the run exits non-zero. Before, the test passed.
- `retake finalize` no longer turns a refused recording into a take. A refused
  recording's `.partial` file now says why in its first line, even when the resources the
  recording created could not be saved to `_resource.take`; `retake finalize` refuses a
  refused `_session.take.partial` and leaves the previous takes unchanged, and
  `retake check` shows the reason. A run that crashed still finalizes.
- When marking a refused `.partial` file or completing a crashed one failed (a full disk,
  for example), its temporary copy (`.take.partial.refusing` or
  `.take.partial.completing`) was left in the takes directory, where `.gitignore` does not
  cover it. It is now removed; `retake check` warns about one that a stopped run left,
  and `retake clean` removes it.
- Two tests that began at the same moment (with `pytest-xdist`, for example) could share
  one take file when their names differed only in case, and the same test could begin
  twice. The second is now refused, as it already was when they ran one after the other.
- A zstd-compressed stream that the provider cut off was recorded as complete. It is now
  recorded as cut off, as with gzip and brotli, so it is dropped when retried or refuses
  the recording.
- `--pacing` with a tiny speed-up factor crashed replay's connection; factors below
  `0.001` are now refused with a clear error.
- Replay now warns about streams that never finished in per-test takes and
  `_session.take`, as it already did for `_main.take`.

## [0.1.0] - 2026-12-06

The first release.

### Added

- `retake record` and `retake replay`: a local proxy that records real Anthropic Messages
  API exchanges into JSONL take files and replays them deterministically, for any language
  or SDK that honours `ANTHROPIC_BASE_URL`.
- Streaming: server-sent events recorded with their timing and replayed with `--pacing`
  (`instant`, `realtime` or a speed factor).
- Error handling while recording: account errors refuse the recording; transient errors
  (429, any 5xx, cut-off streams, failed connections) are dropped when retried successfully;
  `--allow-errors`.
- The control protocol and `pytest-retake`: one take per test, test outcomes (`passed`,
  `failed`, `skipped`), `_session.take` for work outside tests, `--keep-failed` and
  `--allow-failed`.
- `_session.take` dependents: end-of-run finalization, `retake finalize`, `retake clean`
  and `retake init`.
- Redaction before anything reaches disk: built-in patterns for common API keys and private
  keys, user patterns in `retake.toml`, secrets split across stream events, a final scan,
  and withholding of content Retake cannot scan unless `--allow-unscanned`.
- Normalization rules in `retake.toml` (`[match]`): selectors, built-ins for UUIDs,
  timestamps and temporary paths, numbered placeholders, a guard against over-broad rules,
  and per-rule match counts; `retake replay --verbose`.
- Binary content: content-addressed blobs in `_blobs/`, relaxed media matching rules,
  decoded and redacted text inside base64, decompression of gzip, br and zstd responses,
  and multipart uploads.
- `retake check` (static validation of committed takes, including a directory that holds
  several takes directories, such as `examples/`), `retake ls`, `retake upgrade`,
  staleness warnings and `--fail-on-stale`.
- JSON Schemas for takes, `retake.toml` and the `--json` output of `check` and `ls`.
- Resource tracking for Anthropic files and message batches, `_resource.take`, and
  `retake reap` to delete resources recordings left behind.
- Examples: a tool-using refund agent, its streaming variant, and a pytest suite, each with
  recorded takes; `pytest_docs`, a pytest suite showing a session-scoped Files API upload,
  binary content, normalization rules, a user redaction pattern and a skipped test; and
  `curl`, a shell script client.
- Installation without Rust: prebuilt binaries for macOS (arm64, x86_64) and Linux (x86_64,
  arm64, static musl) with a shell installer and a Homebrew formula; the `retake-cli`
  Python wheel, which bundles the binary and which `pytest-retake` depends on; and
  `cargo install retake`. The minimum supported Rust version is 1.88.
- A user guide (mdBook) with the detailed documentation, published with each release at
  `https://simdugas.github.io/retake/`, where the JSON Schemas' `$id`s point
  (`https://simdugas.github.io/retake/schema/`).

[Unreleased]: https://github.com/simdugas/retake/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/simdugas/retake/releases/tag/v0.1.0
