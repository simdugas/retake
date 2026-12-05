# JSON Schemas

Hand-written JSON Schemas (draft 2020-12) for Retake's file formats and machine-readable
output (ADR 0012). They are a contract: `retake check` validates every take against the
schema of its format, and the test suite checks everything Retake writes against them.

| File | Describes |
|---|---|
| `take-v1.schema.json` | One line (record) of a format-1 take |
| `retake-toml.schema.json` | `retake.toml` |
| `check-v1.schema.json` | `retake check --json` output, `"version": 1` |
| `ls-v1.schema.json` | `retake ls --json` output, `"version": 1` |

## `$id`s

Each schema's `$id` is `https://retake.invalid/schema/<file name>`. The `.invalid` host is
a placeholder: the stable host is chosen at release (ADR 0012). Until then, refer to the
files by path or by a URL to a tagged version of this repository. Takes do not reference
their schema: the header's `format` says which one applies.

## Versions

- A take format bump adds `take-v2.schema.json`; `take-v1.schema.json` stays for as long
  as Retake reads format 1 (ADR 0011 item 3).
- `--json` output versions work the same way (`check-v2`, `ls-v2`, ...).
- `retake.toml` has one schema, which changes with Retake releases.

## Takes: rules across lines

A take is JSONL: one JSON object per line, each valid against `take-v1.schema.json`.
Blank lines are ignored. A schema validates one line at a time, so these rules, which
`retake check` and the reader also enforce, are stated here instead:

1. **The header is the first line**, and there is exactly one.
2. **The footer is the last line.** No record follows it. A take without a footer is
   incomplete: replay refuses it and `retake check` reports it as an error.
3. **Exchange numbers are consistent:**
   - each exchange number has exactly one `request` and at most one `response`;
   - a `response` comes after the `request` with the same number (records of concurrent
     exchanges may interleave);
   - `event` and `stream_end` records refer to an exchange whose `response` came before
     them and has `"stream": true`; a stream has at most one `stream_end`, and no `event`
     follows it;
   - a `dropped` record refers to an exchange whose `response` came before it, at most
     once per exchange; both its `exchange` and its `retried_by` (the exchange that
     superseded it) name exchanges that exist, that is, have a `request` in the take;
   - in a finished take, every `request` has a `response`.
4. **Blob references resolve** (ADR 0009 #5): every `{"blob": "sha256:…", "bytes": N,
   "media_type": …}` in a `request` or `response` record (as `body_blob`, in place of a
   base64 block's `data`, or in a `body_multipart` part) names a file
   `<takes-dir>/_blobs/sha256-<hex>.<ext>` whose content has that hash and size. Replay
   refuses a take that breaks this (exit 2); `retake check` reports each missing or
   changed blob.

Rules a reader applies but that do not make a take invalid:

- a streamed exchange without a `stream_end` was still in flight when the recording
  stopped; it is not replayed;
- a take without a footer may end with a cut-off line or a request without a response
  (a crash mid-write); these are dropped when reading.

## Unknown content

Fields a record does not list are allowed and ignored. Record types not listed are
refused, because a new record type can change which exchanges are replayed (ADR 0011
item 2). The take schema therefore accepts exactly the lines Retake accepts.
