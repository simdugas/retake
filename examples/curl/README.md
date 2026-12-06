# `curl`: any client that honours `ANTHROPIC_BASE_URL`

Retake is not tied to an SDK or a language. [`ask.sh`](ask.sh) is a POSIX shell script
that asks Claude one question with `curl`, sending the request to `$ANTHROPIC_BASE_URL`
(the real API when it is unset). Under `retake record` or `retake replay`, that variable
points at Retake's local proxy, which is all a client needs.

`curl` was chosen over a Node.js or other SDK example because it needs no toolchain or
package install: `curl` and `sh` are on every macOS and Linux machine and CI runner.
The script prints the answer's text with `jq` if it is installed, else the raw JSON.

From the repository root, after `cargo build --bins`:

## Replay

No API key, no network:

```sh
env -u ANTHROPIC_API_KEY ANTHROPIC_MODEL=claude-haiku-5-5 \
  ./target/debug/retake replay --takes-dir examples/curl -- examples/curl/ask.sh
```

A request that differs from the recording (try `ANTHROPIC_MODEL=claude-sonnet-5-5`) gets
an HTTP 400 whose body names the difference; `curl --fail-with-body` makes the script
exit non-zero, and so does the run.

## Record

Real, billed API calls; writes `examples/curl/_main.take`:

```sh
ANTHROPIC_API_KEY=... ANTHROPIC_MODEL=claude-haiku-5-5 \
  ./target/debug/retake record --takes-dir examples/curl -- examples/curl/ask.sh
```

The take is recorded by a maintainer with a real API key; until `_main.take` is
committed, CI skips this example. See [Getting started](../../docs/guide/src/getting-started.md)
and [How it works](../../docs/guide/src/how-it-works.md).
