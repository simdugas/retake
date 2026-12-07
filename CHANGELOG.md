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

### Fixed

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
