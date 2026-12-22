# Checking, listing and versions

## Checking takes: `retake check`

`retake check --takes-dir <dir>` checks every take in the takes directory. It runs no
tests and calls no API, so it needs no API key.

For each take, it checks that:

- every line is JSON and matches the take schema of its format, and Retake can read the
  format and every record type
- the rules that span several lines hold, and the take has a footer
- every blob the take refers to exists and matches its hash
- the [guard](normalization.md#the-guard) passes with the current `retake.toml`
- the redaction scan with the current patterns finds no secret

The last check catches secrets added by hand edits, and secrets that a pattern added
after the recording would match. `retake check` reports a secret by line and pattern
name, and never prints it.

Retake looks for a take's blobs in the nearest `_blobs/` between the take and the
directory you checked, or else in that directory's own `_blobs/`. So you can check a
directory that holds several takes directories at once. See
[Blobs](binary-content.md#blobs).

`retake check` also checks `_resource.take`, but doesn't count it as a take, just as
`retake ls` doesn't list it. See [`retake reap`](resources.md).

### Symbolic links

A take, `.partial` file, `_resource.take` or blob that is a symbolic link is an error. So
is a link to a directory inside the takes directory, `_blobs/` included. Retake doesn't
follow these links, and recording and replay refuse a take whose path goes through one.

A link that leads nowhere isn't treated as a missing file. Replay refuses it too, and
recording doesn't replace it. Replace the link with a real file or directory. The takes
directory itself may be a link.

### Warnings

`retake check` warns about:

- leftover `.partial` files, and temporary copies of them that a run left when it stopped
  while rewriting one
- takes recorded by a run that exited with a non-zero code or didn't finish
- takes from failed tests, kept with `--keep-failed`
- streams that never ended
- streams holding an `error` event that recording now refuses or drops (`error_event`)
- responses that aren't streamed, whose error type now makes recording refuse or drop
  them where their status alone didn't, such as a `400` with `billing_error`
  (`error_body`)
- stale takes

[Errors while recording](recording-errors.md) explains which errors recording refuses or
drops. Errors that a recording kept on purpose, with `expect_errors` or `--allow-errors`,
are listed in the take's footer under `kept_errors`, and `retake check` doesn't warn
about them.

### Exit codes

- Errors make `retake check` exit with code 1.
- Warnings exit with code 0, except stale takes with `--fail-on-stale`.
- A missing takes directory or a `retake.toml` that doesn't load exits with code 2.

```text
$ retake check --takes-dir tests/takes
tests/takes/agent/test_booking.take:3: error: schema: /status: "200" is not of type "integer"
tests/takes/agent/test_refund.take:12: error: secret: the current redaction patterns match (anthropic-api-key); remove the secret and re-record the take
tests/takes/_main.take: warning: stale: recorded by Retake 0.1.0; this is Retake 0.2.0
retake check: 14 take(s) in tests/takes checked in 41 ms: 2 error(s), 1 warning(s)
```

### JSON output and pre-commit

`--json` prints the same findings as JSON, with `"version": 1`. Each finding has a
`path`, a `line` when it concerns one line, a `severity`, a `kind` and a `message`.
[`schema/check-v1.schema.json`](https://simdugas.github.io/retake/schema/check-v1.schema.json)
describes the output.

The check takes tens of milliseconds on the example takes, so it can run as a pre-commit
hook. For example, in `.pre-commit-config.yaml`:

```yaml
repos:
  - repo: local
    hooks:
      - id: retake-check
        name: retake check
        entry: retake check --takes-dir tests/takes
        language: system
        pass_filenames: false
        files: '\.take$|^retake\.toml$'
```

## Listing takes: `retake ls`

`retake ls --takes-dir <dir>` lists every take, with:

- its test ID, or its path for `_main.take` and `_session.take`
- its age
- the Retake version that recorded it, or `unknown` for takes recorded before Retake
  saved its version
- the models in its exchanges, both requested and serving
- how the recording ended: `passed`, `failed`, `exit N`, `run unfinished` or
  `incomplete`
- why it is stale, if it is

```text
$ retake ls --takes-dir examples
TEST                                         AGE  RETAKE   MODELS            RESULT  STALE
test_refund.py::test_order_not_arrived       14h  unknown  claude-haiku-5-5  passed  -
test_refund.py::test_refund_half             14h  unknown  claude-haiku-5-5  passed  -
refund/_main.take                            23h  unknown  claude-haiku-5-5  exit 0  -
```

`retake ls` lists a take it can't read with the reason, and exits with code 1 after
listing everything else. It doesn't search a linked directory, and warns about it.

`--json` prints the list as JSON, with `"version": 1`. Each take has `recorded_at`,
`age_seconds`, and `outcome` or `run_exit` as the footer recorded them.
[`schema/ls-v1.schema.json`](https://simdugas.github.io/retake/schema/ls-v1.schema.json)
describes the output.

## Stale takes

A take is **stale** in two cases:

- The API version header that a client sends during replay, `anthropic-version`, differs
  from the recorded one. Only replay can tell this, and the request still matches.
  OpenAI has no such header, so this never applies to OpenAI exchanges.
- An older Retake recorded it. Before 1.0, that means an older minor version, such as 0.3
  against 0.4. From 1.0 on, it means an older major version.

Patch releases never make a take stale, and neither does age. A take without a recorded
Retake version is never stale by version.

Staleness is a warning. `retake replay` lists every stale take at the end of the run:

```text
retake: warning: tests/takes/_main.take is stale (anthropic-version: recorded 2023-06-01, sent 2026-10-21); re-record it
```

With `--fail-on-stale`, or `RETAKE_FAIL_ON_STALE=1`, stale takes make `retake replay` and
`retake check` fail with exit code 1. Use it in CI if you want stale takes to fail the
build.

Staleness has nothing to do with secrets that an older Retake failed to redact.
`retake check` scans every take again with the current patterns.

## Format versions and `retake upgrade`

The header's `format` is a single number. It goes up only for changes that an older
Retake would misread. The format version and the Retake version are independent.

Retake:

- ignores fields it doesn't know
- refuses a take with a record type it doesn't know, with exit code 2, and names the
  type. A new record type always comes with a new format.
- refuses a take in a newer format, with exit code 2, and names both versions. For
  example: `recorded with format 3 by Retake 0.6.0; this is Retake 0.5.2, which reads
  formats 1–2; upgrade Retake`.
- reads the current format and the previous one, the previous one with a warning
- always writes the current format, so re-recording a take upgrades it

`retake upgrade --takes-dir <dir>` rewrites takes in the previous format in the current
one. It changes their bytes but not their meaning. Format 1 is the only format so far, so
today it reports that every take is already current.

`retake upgrade` reports a take it can't read, or one that is a symbolic link, and exits
with code 1. A linked directory does the same.

Before 1.0, any minor release may raise the format, with read support for the previous
format and `retake upgrade`. From 1.0 on, only major releases may.

`retake.toml` has no version key. The `--json` output of `retake check` and `retake ls`
has its own `"version"`.
