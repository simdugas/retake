# Retake

Retake records real LLM API exchanges into "take" files and replays them
deterministically in tests, for any language or SDK.

Tests of LLM agents that call a live API are flaky (the model answers differently from
run to run), slow, cost money on every run, and need an API key wherever they run,
including CI. Retake runs your test command once against the real API and records every
request and response. After that, the same command replays from the recording: no
network, no API key, and the same responses every time.

Retake is early. It is not yet ready for real projects: in particular, redaction is not
implemented yet, so review take files before committing them. See [Status](#status).

## Quick start

The repository includes a small Anthropic agent, [`examples/refund/main.rs`](examples/refund/main.rs),
that uses tools to look up and refund an order, and a take recorded from it,
[`examples/refund/_main.take`](examples/refund/_main.take).

Build Retake and the example:

```sh
cargo build --bins --examples
```

### Replay (no API key)

```sh
env -u ANTHROPIC_API_KEY ANTHROPIC_MODEL=claude-haiku-5-5 \
  ./target/debug/retake replay --takes-dir examples/refund -- ./target/debug/examples/refund
```

The agent runs as usual, but every API response comes from the take:

```text
> refund half of order 100
> (thinking)
> [get_order {"id":100}]
>  {"id":100,"status":"Arrived","total":8000,"refund":0}
> (thinking)
> [refund_order {"amount":4000,"id":100}]
>  order 100 refunded 4000 cents
> I refunded half of order 100: $40.00 (4000 cents) of its $80.00 total. The order had no previous refunds.
retake: replayed 3 exchange(s) from examples/refund/_main.take
```

`ANTHROPIC_MODEL` must match the recording because the model is part of each request.
If a request differs from what was recorded, Retake answers it with an error, explains
the difference, and the run exits non-zero. For example, with
`ANTHROPIC_MODEL=claude-sonnet-5-5`:

```text
retake: no recorded response for POST /v1/messages (retake_no_match):
closest recorded exchange is #0 (first 1 of 1 message(s) identical); it differs in:
  body model: recorded "claude-haiku-5-5", request "claude-sonnet-5-5"
...
retake: replay failed: 1 request(s) had no recorded response (1 unmatched, 0 exhausted)
```

### Record (needs an API key)

```sh
ANTHROPIC_API_KEY=... ANTHROPIC_MODEL=claude-haiku-5-5 \
  ./target/debug/retake record --takes-dir my-takes -- ./target/debug/examples/refund
```

This makes real, billed API calls and writes `my-takes/_main.take`. Recording over an
existing take asks for confirmation on a terminal; elsewhere it needs `--yes` (or
`RETAKE_ASSUME_YES=1`).

### The take file

A take is a JSON Lines file, one record per line:

- a **header** with the format version, the test ID and when it was recorded;
- for each exchange, a **request** record (method, path, allow-listed headers, JSON body)
  and a **response** record (status, allow-listed headers, body). A streamed response
  has no body: it is followed by one **event** record per server-sent event (event
  name, `id`, data, and a millisecond offset) and a **stream_end** record saying how the
  stream ended;
- a **footer** with the wrapped command's exit code. A take without a footer is
  incomplete, and replay refuses it.

Abridged, from `examples/refund/_main.take`:

```text
{"type":"header","format":1,"test_id":"_main","recorded_at":"2026-12-04T16:08:38.386Z"}
{"type":"request","exchange":0,"provider":"anthropic","method":"POST","path":"/v1/messages","headers":[["anthropic-version","2026-10-21"],["content-type","application/json"],["accept","*/*"]],"body":{"max_tokens":1024,"messages":[...],"model":"claude-haiku-5-5","tools":[...]}}
{"type":"response","exchange":0,"status":200,"headers":[["content-type","application/json"],["request-id","req_..."]],"body":{...}}
...
{"type":"footer","run_exit":0}
```

### Streaming

[`examples/refund_stream/main.rs`](examples/refund_stream/main.rs) does the same task
with `"stream": true`: it reads the server-sent events itself, prints text as it
arrives, and rebuilds each assistant message from the events. Its take,
`examples/refund_stream/_main.take`, holds one `event` record per event. Replay serves
the events instantly by default; `--pacing realtime` serves them at the recorded
offsets, so the text appears at the speed it was generated:

```sh
env -u ANTHROPIC_API_KEY ANTHROPIC_MODEL=claude-haiku-5-5 \
  ./target/debug/retake replay --pacing realtime --takes-dir examples/refund_stream \
  -- ./target/debug/examples/refund_stream
```

## How it works

`retake record -- <cmd>` and `retake replay -- <cmd>` start a local HTTP proxy, then run
`<cmd>` with `ANTHROPIC_BASE_URL` pointing at it. Anthropic SDKs, and the example agent,
read that variable, so the command needs no changes and can be in any language: a test
runner, a script, or a binary.

- **Record**: the proxy forwards each request to the real API (your
  `ANTHROPIC_BASE_URL` if you had one set, else `https://api.anthropic.com`) and appends
  the request and response to the take. Streamed (`"stream": true`) responses reach the
  command as they arrive, and each event is appended to the take as it completes.
- **Errors while recording**: an account error (`401`, `402`, `403`) refuses the
  recording. A transient error (`429`, `500`, `529`, a stream the provider cut off, or a
  request that failed to reach the provider, which the client sees as a `502`) is dropped from the take if the same request is then retried successfully, and
  refuses the recording otherwise. A refused recording leaves the previous take in place
  and exits non-zero. `--allow-errors` keeps every response as recorded. Other errors,
  such as `400`, are always kept.
- **Replay**: the proxy never contacts the network. It matches each incoming request
  against the recorded ones by content (method, path, query, the relevant headers and
  the JSON body, ignoring key order and whitespace) and returns the recorded response.
  A request with no match, or more requests than were recorded, fails the run with a
  description of the closest recorded exchange. If `ANTHROPIC_API_KEY` is unset, the
  command gets a placeholder so SDKs that require a key still start.
- **Streams on replay**: recorded events are sent in order. `--pacing` (or
  `RETAKE_PACING`) sets the timing: `instant` (the default), `realtime` (at the recorded
  offsets), or a speed-up factor such as `4`. A stream that the client closed during
  recording ends the same way on replay.
- **Headers**: only allow-listed headers are stored. API keys, other authentication
  headers and cookies are never written to a take.

The exit code is the wrapped command's, or non-zero when the command succeeded but
Retake's part of the run failed.

## Status

Supported today:

- `retake record` and `retake replay` wrapping any command, with one take per run
  (`_main.take`) in `--takes-dir` (default `tests/takes`).
- The Anthropic Messages API, including streamed (server-sent event) responses, with
  replay pacing selected by `--pacing`.
- Content matching with mismatch descriptions, and the header allow-list.
- Refusing or dropping account and transient errors while recording.

Compressed streams are passed through but not recorded.

Roadmap, in order:

1. A pytest plugin, with one take per test.
2. Redaction of secrets and personal data in recorded bodies.
3. Normalization rules, so that values that change on every run (IDs, timestamps) can
   still match.
4. A first release.

## Design

The design decisions are recorded as Architecture Decision Records in
[`docs/adr/`](docs/adr/README.md), covering the take storage model, take granularity and
naming, the write lifecycle, stream representation, redaction, the plugin–proxy
protocol, replay matching and normalization rules.

## Prior art

The closest existing tool is `rig-cassette`, part of the
[Rig](https://github.com/0xPlaygrounds/rig) project. It is a Rust library for recording
and replaying LLM exchanges in Rig's own test suite. Retake differs in that it wraps any
test command and works with any language's SDK through a local proxy, and it matches
requests by content and reports mismatches as readable diffs.

## Building

Retake builds with stable Rust:

```sh
cargo build
cargo test
```

The HTTP client uses reqwest's rustls backend, which depends on `aws-lc-rs`, so a C
compiler is needed to build.

## Licence

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for
inclusion in this work by you, as defined in the Apache-2.0 license, shall be dual
licensed as above, without any additional terms or conditions.
