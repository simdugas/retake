# Changelog

All notable changes to this project are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html) (before 1.0, minor releases may
contain breaking changes; see [ADR 0011](docs/adr/0011-format-versioning.md) for the take
format's own versioning). Retake and `pytest-retake` share version numbers.

## [Unreleased]

## [0.2.0] - 2026-12-08

### Upgrading from 0.1.0

- **Check old takes for leaked secrets.** Retake 0.1.0 could write a secret in clear into
  a take in three cases: a GitHub, AWS, Slack or Google key right after a JSON escape such
  as `\n` (in a streamed tool call's `partial_json`, or in an NDJSON or other non-JSON
  body); a JSON number that one of your `retake.toml` redact patterns matches; and the
  tail of a secret after two overlapping matches. After upgrading, run `retake check` on
  every takes directory, with the `retake.toml` you record with. It reports the first two
  cases as `secret` errors, where 0.1.0's `retake check` passed them; a number is found
  only while its pattern is still configured. A tail left by overlapping matches may
  match no pattern, so `retake check` may not report it; such a take's requests no
  longer match on replay. Re-record every take that is reported, or whose requests
  include a key a user pattern only partly covered, and rotate any key that may have
  been in a tool call, a streamed body or a number: a take already pushed may have been
  copied.
- **Re-record your takes.** Takes recorded by 0.1.0 are stale under 0.2.0 (an older minor
  version before 1.0, [ADR 0010](docs/adr/0010-metadata-and-staleness.md)): they still
  replay, with a warning, and fail only with `--fail-on-stale`. The take format is still
  1, so `retake upgrade` has nothing to do.
- **Python 3.10 or later** is required by `pytest-retake` and `retake-cli`.
- **Some recordings that 0.1.0 kept are now refused**, and the test fails:
  - an `error` event in the middle of a stream, and an error response whose JSON body
    names a stricter error type than its status, unless the test keeps them with
    `expect_errors` or the run uses `--allow-errors` (see Changed);
  - a recording whose footer could not be written, or that hit any other failed write;
  - a take, `.partial` file, blob or `_resource.take` that is a symbolic link (`retake
    check` skips a linked take);
  - a `retake.toml` redact pattern that can match an empty string in context, such as
    `'\b'` or `'^'` (the file is refused when it loads);
  - resource records with an empty `provider`, `kind` or `id` (a take holding one is
    refused when read).
- **A redacted JSON number replays as a string.** A number that a pattern matches is now
  stored as a string holding the placeholder (`"<redacted:acct:1>"`), and that string is
  what replay returns.
- **Human output escapes invisible characters.** `retake show`, `ls`, `check` and the
  other commands show bidirectional controls, zero-width characters and tags escaped
  (`\u{200d}`), so emoji joined by a zero-width joiner, and text using a zero-width
  non-joiner, appear escaped. `--json` output is unchanged.

### Added

- `retake show` prints a take readably: when and by which Retake it was recorded, how its
  run ended, and whether it is stale, then each exchange as a conversation (system
  prompt, new turns, the reply's text, tool calls, thinking, stop reason, and usage).
  Streams are assembled from their events, with how they ended; blobs are shown as
  references, never their content. Takes are named by file, path, or test ID; `--full`
  cuts nothing, and `--exchange N` shows one exchange.
- A take's footer lists the exchanges whose account or transient errors were kept on
  purpose, with `expect_errors` or `--allow-errors` (`kept_errors`, an optional field; the
  take format stays 1). `retake check` does not warn about those errors.

### Changed

- `pytest-retake` and `retake-cli` require Python 3.10 or later. Python 3.9 reached its
  end of life in October 2025, and the patched versions of pytest and anyio no longer
  support it.
- An `error` event in the middle of a stream (such as `overloaded_error` in a `200`
  response) now counts as an error of its type while recording, not a success.
  Overloads, API errors, rate limits, and unknown error types are dropped when the same
  request is retried successfully, and otherwise refuse the recording; authentication,
  permission, and billing errors refuse it; request errors are kept. To keep such
  errors, list their types in `expect_errors` (for example
  `expect_errors=[529, "overloaded_error"]` with `pytest-retake`) or pass
  `--allow-errors`.
- An error response that is not streamed is classified by its status and its JSON body's
  `error.type` together, and the stricter decides: a `400` with `billing_error` refuses
  the recording like a `402`, a `400` with `overloaded_error` is transient, and a `401`
  stays an account error whatever its body. A body that is not JSON, or names no type, is
  classified by its status as before. Error types in `expect_errors` match these errors
  too (`"billing_error"` keeps a `400` or `402` billing error), and a status still keeps
  every error of that status.
- How a stream ended is combined with its status the same way: a `401`, `402` or `403`
  stream that the provider cut off is now an account error, not a transient one.
- `retake check` warns about existing takes holding an error that recording now refuses
  or drops (`error_event`, `error_body`), except errors the take's footer says were kept
  on purpose; takes recorded before `kept_errors` existed keep warning until they are
  re-recorded. `retake show` says how each error is classified.
- A recording run that makes no requests outside tests (such as `pytest -k`) keeps
  `_session.take` and says so, and finalizes without re-recording its dependents. Before,
  it deleted `_session.take` without saying so, and the tests that used it then failed on
  replay. To drop a `_session.take` that is no longer used, delete it.

### Fixed

- A write that failed while recording (a full disk, an unwritable `_blobs/`, or a footer
  that could not be written) no longer replaces the previous take with an incomplete or
  unreadable one, and the test no longer passes. The recording is refused: the previous
  take stays, the new one is kept as a `.partial` file marked refused, and the run exits
  non-zero.
- `retake finalize` no longer turns a refused recording into a take. A refused `.partial`
  file says why in its first line, even when the recording's resources could not be
  saved to `_resource.take`, and `retake check` shows the reason; `retake finalize`
  refuses a refused `_session.take.partial` and leaves the previous takes unchanged. A
  run that crashed still finalizes.
- When the resources of a discarded recording, or of a take being replaced, cannot be
  saved to `_resource.take`, the `.partial` or the old take is kept, so `retake reap` can
  still find them. Records appended after an interrupted write to `_resource.take` no
  longer join the torn line and get lost.
- Temporary copies (`.take.partial.refusing`, `.take.partial.completing`) left by a failed
  write are removed; `retake check` warns about one a stopped run left, and `retake
  clean` removes it. `retake clean` no longer says there are no leftovers and then
  removes some of these.
- Replay decided whether a take was shared, and which `tests`-scoped rules applied, from
  the take's own header, so a test's take whose header said `_session` let the test pass
  with recorded calls it never made. The take the run opened now decides; a take whose
  header names the other kind is refused, and `retake check` reports a `_main.take` or
  `_session.take` whose header names something else. A test's take recorded under
  another test ID replays with a warning.
- Text in a request that looked like a placeholder (`delete <UUID_1>`) matched a recorded
  request with a real UUID there, and characters U+E000 to U+E006 in a request could act
  as the matcher's internal markers. Both are now compared as plain text.
- A `resource` record with an empty or very short ID made every test take a dependent of
  `_session.take`. IDs under 8 characters are now ignored, and records with an empty
  `provider`, `kind` or `id` are refused when a take is read or written, in release
  builds too, as the take schema requires; `retake reap` skips them.
- An interrupted stream (cut off by the provider, or closed by the client) could lose its
  last events on replay, and when passing a cut-off stream through while recording: the
  client saw the connection break first. The client now gets every event before the
  connection breaks.
- When a client closed a stream while recording, the take could miss its last events,
  say the client closed a stream the provider had ended, or, if the wrapped command
  exited right away, lose the whole stream. The take now has every event the client
  received.
- A zstd-compressed stream that the provider cut off was recorded as complete. It is now
  recorded as cut off, as with gzip and brotli.
- Recordings writing the same blob from several threads no longer fail with "No such
  file or directory".
- With `pytest-retake`, a request from work that outlived its test (an asyncio task, a
  thread, or a thread-pool job) was recorded into the take of whichever test was running,
  or into `_session.take`. It now keeps the ID of the test that started it, so Retake
  rejects it as a late request and lists it at the end of the run
  (`--fail-on-late-requests` fails the run). Work started outside tests still follows the
  test that is running.
- A test whose `test/end` was still waiting for its requests when the run stopped was not
  reported. It is now listed as unfinished and fails the run.
- Two tests that began at the same moment (with `pytest-xdist`, for example) could share
  one take file when their names differed only in case, and the same test could begin
  twice. The second is now refused.
- `--inflight-timeout` accepted any number of seconds, and a huge value wrapped around so
  the plugin timed out `test/end` almost at once. It is now at most 86400 (a day).
- `--pacing` with a tiny speed-up factor crashed replay's connection; factors below
  `0.001` are now refused with a clear error.
- A `retake.toml` redact pattern that matches an empty string only in context, such as
  `'\b'` or `'^'`, was accepted, and the proxy then hung on the first request that
  contained a word. Such a pattern is now refused when the file loads, like one that
  matches the empty string on its own.
- Replay now warns about streams that never finished in per-test takes and
  `_session.take`, as it already did for `_main.take`.
- `retake show --full` still cut a single-line text part of a multipart request after
  200 characters.

### Security

- **Secrets written to takes in clear** (see "Upgrading from 0.1.0" for takes recorded by
  0.1.0). A GitHub, AWS, Slack or Google key right after a JSON escape such as `\n` (in a
  streamed tool call's `partial_json`, or in a non-JSON body such as NDJSON) was written
  in clear and passed the final scan: the escape's letter hid the key's start. Text is
  now also scanned with JSON escapes read as spaces, and a redaction right after a
  backslash that ends one tool-call delta no longer breaks the reassembled JSON.
- JSON numbers were never redacted, so `{"acct": 123456789012}` was stored as is even when
  a redact pattern matched the number. Such a number is now stored as a string holding
  the placeholder, and still matches on replay.
- When two patterns matched overlapping text (a user pattern ending inside a known key,
  or two known formats run together), only the earlier match was redacted and the rest
  of the secret was written in clear. The whole overlapping stretch is now one
  placeholder, in requests, responses and streams.
- **Credentials printed or sent elsewhere.** `retake record` followed redirects from the
  provider, sending the API key and request body to the redirect's destination; the
  redirect now goes to the client as sent, and `retake reap` no longer follows redirects
  either. A username or password in `--record-anthropic-url` (or `ANTHROPIC_BASE_URL`),
  including a password containing `/`, `?` or `#`, and a key in a request's query, were
  printed at startup, in the summary and in errors, and sent to the client in an error
  response; they are now left out or redacted, also by `retake reap`.
- **Symbolic links in a takes directory.** A take, `.partial` file, blob or
  `_resource.take` that is a link is now refused, and temporary files are created only
  where nothing exists, so a link committed to a repository can no longer make a
  recording, `retake finalize`, `retake clean` or `retake reap` overwrite a file
  elsewhere, or make `retake check` read `/dev/zero` until memory runs out. Blobs are
  read no further than their recorded size.
- **Terminal escapes from takes.** `retake show` and `retake ls` printed control
  characters from a take as they were, and `retake check`, `retake finalize`, `retake
  reap`, `retake record`, replay's warnings and the matcher's messages printed file
  names, versions, reasons and other strings from a take unescaped, so a take could set
  the terminal's title, clear its screen or add links. They are now escaped (`\x1b`), as
  are bidirectional overrides and isolates, zero-width characters and tags (`\u{202e}`).
  `retake show` also escapes newlines and tabs in one-line values (test ID, model, path,
  IDs, tool names), which could forge header lines such as `result passed`. `--json`
  output is unchanged.
- **Unbounded memory and stack.** A compressed response now decodes to at most 64 MiB
  (past that, a body is withheld from the take and passed through as sent, and a stream
  is cut off as an upstream error), and a streamed event to at most 16 MiB. A take whose
  blob references stand for more than 1 GiB in total is refused, and each blob is read
  and verified once. JSON nested inside strings is parsed at most 4 strings and 128
  levels deep, where a deep tool result overflowed the stack in replay and `retake
  check`. Control calls check their token before reading the body, and the body is
  limited to 1 MiB.
- **Layered compression.** A response with several `content-encoding` lines was decoded
  by its first only, so a still-compressed body could be stored as a blob with
  `--allow-unscanned`, or a compressed stream recorded as text. Layered encodings are now
  not decoded: the body is withheld, the stream is not recorded, and the client gets
  either as sent.
- The run's `RETAKE_TOKEN` comes from the operating system's secure random number
  generator and is checked in constant time.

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

[Unreleased]: https://github.com/simdugas/retake/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/simdugas/retake/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/simdugas/retake/releases/tag/v0.1.0
