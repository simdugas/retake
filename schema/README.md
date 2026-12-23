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

Each schema's `$id` is `https://simdugas.github.io/retake/schema/<file name>` (ADR 0013
item 5): the guide's build (`docs/guide/build.sh`) copies this directory's schemas there.
The site is not deployed yet; until it is, refer to the files by path or by a URL to a
tagged version of this repository. Takes do not reference their schema: the header's
`format` says which one applies.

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
   - in a finished take, every `request` has a `response`;
   - a `resource` record without `take` names, in `exchange`, an exchange whose
     `response` came before it.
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
  (a crash mid-write); these are dropped when reading;
- a header with `refused` marks the `.partial` a refused recording leaves for debugging;
  it has no footer, and `retake finalize` refuses it instead of completing it.

## Resource records and `_resource.take`

A `resource` record notes a server-side resource an exchange created or deleted (ADR 0001
item 4, ADR 0003 item 9). Retake writes one, right after the exchange's records, when a
request to one of the endpoints below succeeds (2xx); the created ID is the response
body's `id`, the deleted one the path's last segment.

```text
{"type":"resource","exchange":2,"provider":"anthropic","kind":"file","id":"file_011CNha8iCJcU1wXNR6q4V8w","action":"created"}
{"type":"resource","exchange":4,"provider":"anthropic","kind":"file","id":"file_011CNha8iCJcU1wXNR6q4V8w","action":"deleted"}
```

| Provider | `kind` | Created by | Deleted by |
|---|---|---|---|
| `anthropic` | `file` | `POST /v1/files` | `DELETE /v1/files/{id}` |
| `anthropic` | `message_batch` | `POST /v1/messages/batches` | `DELETE /v1/messages/batches/{id}` |
| `openai` | `file` | `POST /v1/files` | `DELETE /v1/files/{id}` |

A resource is outstanding when a record says it was `created` and none says it was
`deleted` or `reaped`. Replay ignores these records (ADR 0007 item 17).

`_resource.take` in the takes directory (ADR 0002 item 8) is a format-1 take holding only
a header (`"test_id": "_resource"`) and `resource` records, without a footer, since it is
appended to across runs. It receives the outstanding resources of recordings that are
discarded or refused, of takes a new recording replaced or removed, and of `.partial`
files `retake clean` removes; each such record also has `take` (where it came from,
relative to the takes directory) and `test_id`, and its `exchange` refers to that take.
`retake reap` never modifies committed takes: it removes the entries it settles from
`_resource.take`, and marks resources it deleted that a committed take still names with
`"action":"reaped"` (no `exchange`) there.

## Unknown content

Fields a record does not list are allowed and ignored. Record types not listed are
refused, because a new record type can change which exchanges are replayed (ADR 0011
item 2). The take schema therefore accepts exactly the lines Retake accepts.
