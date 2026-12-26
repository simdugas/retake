# Changelog

All notable changes to this project are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html) (before 1.0, minor releases may
contain breaking changes; see [ADR 0011](docs/adr/0011-format-versioning.md) for the take
format's own versioning). Retake and `pytest-retake` share version numbers.

## [Unreleased]

## [0.3.0] - 2026-12-26

### Upgrading from 0.2

- **Re-record tests that also call OpenAI.** `retake record` and `retake replay` now set
  `OPENAI_BASE_URL` for the command they run, so OpenAI SDKs that read it send their
  requests to Retake, whichever OpenAI API they call. Earlier versions let those requests
  go straight to OpenAI. A take recorded before 0.3.0 does not hold them, so they fail on
  replay until you record the take again. To keep a client's requests out of Retake, give
  it OpenAI's own URL in code.

- **Re-record your other takes when convenient.** Takes recorded by 0.2 are stale under
  0.3.0 ([ADR 0010](docs/adr/0010-metadata-and-staleness.md)). They still replay with a
  warning, and fail only with `--fail-on-stale`. The take format is still 1, so
  `retake upgrade` has nothing to do.

- **Upgrade everyone who replays OpenAI takes.** Retake 0.2 cannot read a take that holds
  an OpenAI exchange.

### Added

- Support for the OpenAI Chat Completions API. `retake record` and `retake replay` now set
  `OPENAI_BASE_URL` as well as `ANTHROPIC_BASE_URL`, so one take can hold calls to both.
  During replay, `OPENAI_API_KEY` gets a placeholder when it is unset.
- `--record-openai-url` (`RETAKE_RECORD_OPENAI_URL`) sets where `retake record` sends
  OpenAI requests. It takes the URL as the SDK does, ending in `/v1`, and defaults to your
  `OPENAI_BASE_URL`, else `https://api.openai.com/v1`.
- OpenAI errors are classified by their code or type. A `429` with `insufficient_quota`
  refuses the recording instead of being retried, and a Chat Completions stream that ends
  without `data: [DONE]` counts as cut off by the provider.
- Requests to the OpenAI Responses API are recorded and replayed too, streamed or not. The
  API is not fully supported yet: `retake show` does not print its exchanges as a
  conversation, and most normalization selectors do not cover them.
- Normalization selectors cover OpenAI requests, and `embedded-json` compares the JSON in
  OpenAI tool-call arguments regardless of key order and whitespace.
- Files uploaded to OpenAI while recording are tracked like Anthropic files, and
  `retake reap` deletes them with your `OPENAI_API_KEY`, sending `OPENAI_ORG_ID` and
  `OPENAI_PROJECT_ID` when set. `retake reap --record-openai-url` sets where it sends
  them.
- `retake reap` deletes each provider's resources on its own: when one provider's key is
  missing, it still deletes the other's, reports what it couldn't delete and exits with
  code 1.
- `retake show` shows OpenAI Chat Completions exchanges as conversations, as it does
  Anthropic's: the system prompt (from `system` and `developer` messages), the new turn,
  tool calls with their parsed arguments, tool results, refusals, the finish reason and
  token usage. Streams are assembled from their chunks, with tool-call fragments joined.

## [0.2.3] - 2026-12-12

### Changed

- The shell installer now puts `retake` in `~/.local/bin`, not `~/.cargo/bin`. If you set
  `XDG_BIN_HOME`, it uses that folder instead. It adds the folder to your `PATH`.
- `RETAKE_INSTALL_DIR` now names the folder `retake` goes in. Before, the installer put
  `retake` in a `bin` folder inside it.
- If you used the shell installer before, delete the old copy, which your shell may still
  run first: `rm ~/.cargo/bin/retake`. The installer warns that `retake` is "shadowed"
  while it is there.
- The [user guide](https://simdugas.github.io/retake/) is rewritten to be easier to read.
  Retake behaves the same.

Nothing else changed: `cargo install retake`, `pip install pytest-retake` and the Homebrew
formula work as before.

## [0.2.2] - 2026-12-10

### Security

- Retake now redacts secrets spelled with JSON escapes, such as `\u0067hp_…` for a
  GitHub token `ghp_…`. Retake 0.2.1 and earlier could write such a secret to a take unredacted,
  and `retake check` did not report it. It could be in a streamed reply, in JSON text
  inside a string, or in a body that is not a single JSON document, such as NDJSON.

  **Run `retake check` after you upgrade**, on every takes directory, with the
  `retake.toml` you record with. It may now fail on takes that passed before. If it
  reports a secret, replace that key, because someone may have copied a take you pushed.
  Then record the take again.

  Retake reads up to three levels of escaping. It does not find a secret escaped more
  often than that.

### Changed

- The same secret now gets the same placeholder whether or not it is written with JSON
  escapes. Re-record a take if one request in it holds the same private key (PEM) twice,
  once with real line breaks and once with `\n`. That request no longer matches on replay,
  and `retake check` does not warn about it. The same applies to any other secret your own
  patterns redacted in both spellings.
- `retake record` refuses to replace a take that is a symbolic link or that it cannot
  open. It used to replace the take, and `retake reap` could lose track of the resources
  recorded in it. A linked `_main.take` blocks every recording in that takes directory,
  even one that would not write to it.
- A symbolic link that leads nowhere now counts as a link everywhere, not as a missing
  file:
  - `retake replay` says that the take is a link, not that no take was recorded.
  - `retake record` exits 2 when `_session.take` is such a link. So does `retake finalize`
    when a run left recordings to finalize.
  - `retake finalize` exits 2 when `_session.take.partial` is one.
  - `retake reap` deletes nothing and exits 2 when `_resource.take` is one.
- `retake clean` removes no blobs and exits 2 when a take is a symbolic link. It used to
  delete blobs that only the linked take uses. It still removes leftover `.partial` files.
- `retake clean --dry-run` lists the resources that `retake clean` would save, and exits 2
  if it could not save them.

### Fixed

- `retake record` warns when the take it replaces holds lines it cannot read, since
  `retake reap` cannot list a resource recorded there.
- `retake reap` warns about each linked take, whose resources it cannot list, and
  `retake finalize` about each linked `.partial` file, which it does not finalize.
- Messages escape the names of files in the takes directory, so a committed file cannot
  send control sequences to your terminal or forge a line of output.

## [0.2.1] - 2026-12-10

### Security

- Retake no longer follows symbolic links to directories inside the takes directory,
  `_blobs` included. Retake 0.2.0 read and wrote files through them, so a pull request
  that added such a link could make a recording write files outside the takes directory.
  With a linked `_blobs`, `retake clean` could also delete files there.

### Changed

- Recording and replay refuse a take when it or one of its blobs is in a linked directory.
  Replace the link with a real directory. The takes directory itself may still be a link.
- Other commands also report a linked directory:
  - `retake check` and `retake upgrade` fail with exit code 1.
  - `retake clean` removes no blobs and exits 2.
  - `retake ls`, `retake show`, `retake reap` and `retake finalize` warn.
- A broken link in the takes directory counts as a linked directory, unless it has the
  name of a take or `.partial` file. `retake check` therefore fails on it.

### Fixed

- `retake check`, `retake ls`, `retake show` and `retake upgrade` no longer skip a take
  that is a symbolic link. They report it and exit 1. `retake check` does the same for a
  linked `.partial` file.
- `retake clean` no longer skips a linked `.partial` file. It removes the link and leaves
  its target alone.
- The error for a take that cannot be opened names the file once, not up to three times.

## [0.2.0] - 2026-12-10

### Upgrading from 0.1.0

- **Check old takes for leaked secrets.** Retake 0.1.0 could write these secrets to a take
  in plain text:
  - a GitHub, AWS, Slack or Google key right after a JSON escape such as `\n`
  - a JSON number that matches one of your redact patterns
  - the end of a secret that two overlapping patterns matched

  Run `retake check` on every takes directory, with the `retake.toml` you record with. It
  may miss the third case. Re-record every take it reports, and every take whose requests
  include a key that your own pattern covers only in part. Rotate any key that may have
  leaked, because someone may have copied a take you pushed.

- **Re-record your takes.** Takes recorded by 0.1.0 are stale under 0.2.0
  ([ADR 0010](docs/adr/0010-metadata-and-staleness.md)). They still replay with a warning,
  and fail only with `--fail-on-stale`. The take format is still 1, so `retake upgrade`
  has nothing to do.

- **Use Python 3.10 or later.** `pytest-retake` and `retake-cli` require it.

- **Expect new refusals.** Retake 0.2.0 refuses some things that 0.1.0 accepted:
  - A recording with an `error` event in the middle of a stream, or an error response
    whose JSON body names a stricter error type than its status. To keep these errors, use
    `expect_errors` or `--allow-errors`. See "Changed" for the rules.
  - A recording with a failed write, including its footer.
  - A take, `.partial` file, blob or `_resource.take` that is a symbolic link.
    `retake check` skips a linked take.
  - A `retake.toml` with a redact pattern that can match an empty string in context, such
    as `'\b'` or `'^'`.
  - A take that holds a resource record with an empty `provider`, `kind` or `id`.

- **Redacted JSON numbers replay as strings.** When a pattern matches a number, Retake
  stores a string that holds the placeholder, such as `"<redacted:acct:1>"`. Replay
  returns that string.

- **Commands escape invisible characters.** Bidirectional controls, zero-width characters
  and tags appear as escapes such as `\u{200d}`. This changes how emoji joined by a
  zero-width joiner look, and text that uses a zero-width non-joiner. `--json` output is
  unchanged.

### Added

- `retake show` prints a take as a conversation. It shows when the take was recorded, by
  which Retake, how its run ended and whether it is stale.
- A take's footer has an optional `kept_errors` field. It lists the exchanges whose
  account or transient errors were kept by `expect_errors` or `--allow-errors`.
  `retake check` does not warn about those errors.

### Changed

- `pytest-retake` and `retake-cli` require Python 3.10 or later. Python 3.9 reached its
  end of life in October 2025, and the patched versions of pytest and anyio do not support
  it.

- An `error` event in the middle of a stream, such as `overloaded_error` in a `200`
  response, now counts as an error while recording:
  - Overloads, API errors, rate limits and unknown types are dropped when a retry of the
    same request succeeds. Otherwise they refuse the recording.
  - Authentication, permission and billing errors refuse the recording.
  - Request errors are kept.

  To keep an error that would refuse the recording, list its type in `expect_errors`, for
  example `expect_errors=[529, "overloaded_error"]` with `pytest-retake`, or pass
  `--allow-errors`.

- Retake classifies an error response that is not streamed by its status and the
  `error.type` in its JSON body. The stricter of the two decides:
  - A `400` with `billing_error` refuses the recording, like a `402`.
  - A `400` with `overloaded_error` is transient.
  - A `401` is an account error whatever its body.

  If the body is not JSON or names no type, the status decides, as before. Error types in
  `expect_errors` match these errors too, so `"billing_error"` keeps a `400` or `402`
  billing error. A status in `expect_errors` still keeps every error with that status.

- A `401`, `402` or `403` stream that the provider cut off is now an account error. It was
  a transient error.

- `retake check` warns about a take that holds an error that recording now refuses or
  drops (`error_event`, `error_body`). It does not warn about errors listed in
  `kept_errors`. Takes recorded before that field existed keep warning until you re-record
  them. `retake show` says how Retake classifies each error.

- A recording run that makes no requests outside tests, such as `pytest -k`, now keeps
  `_session.take` and says so. It finalizes without re-recording the tests that depend on
  it. In 0.1.0 such a run deleted `_session.take` without a message, and those tests then
  failed on replay. If you no longer need a `_session.take`, delete it.

### Fixed

- A failed write while recording no longer replaces the previous take with an incomplete
  or unreadable one, and the test no longer passes. Causes include a full disk, an
  unwritable `_blobs/` and a footer that could not be written. Retake now refuses the
  recording, keeps the previous take, marks the new `.partial` file as refused and exits
  non-zero.
- `retake finalize` no longer turns a refused recording into a take. The first line of a
  refused `.partial` file gives the reason, even when Retake could not save the
  recording's resources to `_resource.take`. `retake check` shows the reason. If
  `_session.take.partial` is refused, `retake finalize` stops and leaves the previous
  takes unchanged. You can still finalize a run that crashed.
- If Retake cannot save resources to `_resource.take`, it keeps the `.partial` of a
  discarded recording, or the old take that was being replaced. `retake reap` can then
  still find the resources. Records appended after an interrupted write to
  `_resource.take` are no longer lost.
- Retake removes the temporary copies that a failed write leaves
  (`.take.partial.refusing`, `.take.partial.completing`). `retake check` warns about a
  copy left by a stopped run, and `retake clean` removes it. `retake clean` no longer
  reports that there are no leftovers before it removes these copies.
- A test's take whose header said `_session` let the test pass when it skipped recorded
  calls, because replay trusted the header. Replay now uses the take that the run opened
  to decide whether it is shared and which `tests`-scoped rules apply:
  - Replay refuses a take whose header names the other kind.
  - A test's take recorded under another test ID replays with a warning.
  - `retake check` reports a `_main.take` or `_session.take` whose header names something
    else.
- Request text that looked like a placeholder, such as `delete <UUID_1>`, matched a
  recorded request with a real UUID. Characters U+E000 to U+E006 in a request could act as
  the matcher's internal markers. Retake now compares both as plain text.
- A `resource` record with an empty or very short ID made every test take depend on
  `_session.take`. Retake now ignores IDs under 8 characters. It refuses records with an
  empty `provider`, `kind` or `id` when it reads or writes a take. `retake reap` skips
  them.
- The client could miss the last events of an interrupted stream. This happened on replay,
  and while recording a stream that the provider cut off. The client now gets every event
  before the connection breaks.
- When a client closed a stream while recording, the take could miss the last events, or
  say that the client closed a stream that the provider had ended. If the wrapped command
  exited right away, the take could lose the whole stream. The take now has every event
  that the client received.
- A zstd-compressed stream that the provider cut off was recorded as complete. Retake now
  records it as cut off, as it does for gzip and brotli.
- Recordings that write the same blob from several threads no longer fail with "No such
  file or directory".
- With `pytest-retake`, an asyncio task, thread or thread-pool job that outlived its test
  could send a request that was recorded into another test's take or `_session.take`. The
  request now keeps the ID of the test that started it. Retake rejects it as a late
  request and lists it at the end of the run. `--fail-on-late-requests` fails the run.
  Work started outside tests still follows the running test.
- If the run stopped while a `test/end` call was waiting for requests, Retake did not
  report that test. It now lists the test as unfinished and fails the run.
- Two tests that began at the same moment, for example with `pytest-xdist`, could share a
  take file if their names differed only in case. The same test could also begin twice.
  Retake now refuses the second.
- A huge `--inflight-timeout` value wrapped around, so the plugin timed out `test/end`
  almost at once. The maximum is now 86400 seconds, which is one day.
- A `--pacing` factor below `0.001` crashed the replay connection. Retake now refuses it
  with an error.
- A `retake.toml` redact pattern that can match an empty string in context, such as `'\b'`
  or `'^'`, made the proxy hang on the first request that contained a word. Retake now
  refuses the pattern when it loads the file.
- Replay now warns about unfinished streams in per-test takes and `_session.take`, as it
  already did for `_main.take`.
- `retake show --full` no longer cuts a single-line text part of a multipart request after
  200 characters.

### Security

- Retake wrote a GitHub, AWS, Slack or Google key to the take in plain text when the key
  came right after a JSON escape such as `\n`. This happened in a streamed tool call's
  `partial_json` and in non-JSON bodies such as NDJSON. The letter of the escape hid the
  start of the key, and the final scan missed it too. Retake now also scans text with JSON
  escapes read as spaces. A redaction right after a backslash that ends a tool-call delta
  no longer breaks the reassembled JSON.
- Retake never redacted JSON numbers, so it stored `{"acct": 123456789012}` unchanged even
  when a redact pattern matched the number. It now stores the number as a string that
  holds the placeholder. The request still matches on replay.
- When two patterns matched overlapping text, Retake redacted only the earlier match and
  wrote the rest of the secret in plain text. One placeholder now replaces all of the
  overlapping text in requests, responses and streams.
- `retake record` followed redirects from the provider, and sent the API key and request
  body to the new address. It now passes the redirect to the client. `retake reap` no
  longer follows redirects either.
- Retake printed the username and password in `--record-anthropic-url` or
  `ANTHROPIC_BASE_URL`, and any key in a request's query. They appeared at startup, in the
  summary, in errors and in error responses to the client. Retake and `retake reap` now
  remove or redact them, including passwords that contain `/`, `?` or `#`.
- A symbolic link committed to a takes directory could make a recording,
  `retake finalize`, `retake clean` or `retake reap` overwrite a file elsewhere. It could
  also make `retake check` read `/dev/zero` until memory ran out. Retake now refuses a
  take, `.partial` file, blob or `_resource.take` that is a link. It creates temporary
  files only where nothing exists, and reads a blob no further than its recorded size.
- A take could set the terminal's title, clear its screen or add links, because most
  commands printed its strings unescaped. Every command now escapes control characters as
  `\x1b`, and bidirectional controls, zero-width characters and tags as `\u{202e}`.
  `retake show` also escapes newlines and tabs in one-line values, which could forge
  header lines such as `result passed`. `--json` output is unchanged.
- Retake now limits the memory and stack that a response or take can use:
  - A compressed response decodes to at most 64 MiB. Past that, Retake withholds a body
    from the take and passes it to the client as sent, or cuts off a stream as an upstream
    error.
  - A streamed event is at most 16 MiB.
  - Retake refuses a take whose blob references total more than 1 GiB. It reads and
    verifies each blob once.
  - Retake parses JSON inside strings at most 4 strings and 128 levels deep. A deeply
    nested tool result overflowed the stack in replay and `retake check`.
  - Retake checks a control call's token before it reads the body, and limits the body to
    1 MiB.
- Retake decoded a response with several `content-encoding` lines by the first line only.
  It could store a compressed body as a blob with `--allow-unscanned`, or record a
  compressed stream as text. It now decodes neither. It withholds the body or does not
  record the stream, and the client gets the response as sent.
- The run's `RETAKE_TOKEN` now comes from the operating system's secure random number
  generator. Retake checks it in constant time.

## [0.1.0] - 2026-12-06

The first release.

### Added

- `retake record` and `retake replay`: a local proxy that records real Anthropic Messages
  API exchanges into JSONL take files and replays them deterministically, for any language
  or SDK that honours `ANTHROPIC_BASE_URL`.
- Streaming: server-sent events recorded with their timing and replayed with `--pacing`
  (`instant`, `realtime` or a speed factor).
- Error handling while recording: account errors refuse the recording; transient errors
  (429, any 5xx, cut-off streams, failed connections) are dropped when retried
  successfully; `--allow-errors`.
- The control protocol and `pytest-retake`: one take per test, test outcomes (`passed`,
  `failed`, `skipped`), `_session.take` for work outside tests, `--keep-failed` and
  `--allow-failed`.
- `_session.take` dependents: end-of-run finalization, `retake finalize`, `retake clean`
  and `retake init`.
- Redaction before anything reaches disk: built-in patterns for common API keys and
  private keys, user patterns in `retake.toml`, secrets split across stream events, a
  final scan, and withholding of content Retake cannot scan unless `--allow-unscanned`.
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
- Examples: a tool-using refund agent, its streaming variant, and a pytest suite, each
  with recorded takes; `pytest_docs`, a pytest suite showing a session-scoped Files API
  upload, binary content, normalization rules, a user redaction pattern and a skipped
  test; and `curl`, a shell script client.
- Installation without Rust: prebuilt binaries for macOS (arm64, x86_64) and Linux
  (x86_64, arm64, static musl) with a shell installer and a Homebrew formula; the
  `retake-cli` Python wheel, which bundles the binary and which `pytest-retake` depends
  on; and `cargo install retake`. The minimum supported Rust version is 1.88.
- A user guide (mdBook) with the detailed documentation, published with each release at
  `https://simdugas.github.io/retake/`, where the JSON Schemas' `$id`s point
  (`https://simdugas.github.io/retake/schema/`).

[Unreleased]: https://github.com/simdugas/retake/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/simdugas/retake/compare/v0.2.3...v0.3.0
[0.2.3]: https://github.com/simdugas/retake/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/simdugas/retake/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/simdugas/retake/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/simdugas/retake/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/simdugas/retake/releases/tag/v0.1.0
