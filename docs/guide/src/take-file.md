# The take file

A take is a JSON Lines file, so each line is one JSON record. You can read a take in any
text editor, or print it in a readable form with [`retake show`](showing-takes.md).

## Records

The header is always the first line and the footer the last. Between them, each exchange
is a request record followed by a response record.

| Record | What it holds |
|---|---|
| `header` | The format version, the test ID, when the recording started, and the version of Retake that recorded it. Takes recorded before Retake saved its version don't have one. |
| `request` | The method, path, query, allow-listed headers and body. |
| `response` | The status, allow-listed headers and body. A streamed response has no body. Its events follow it instead. |
| `event` | One server-sent event of a streamed response: its name, `id`, data, and the time in milliseconds since the response headers arrived. |
| `stream_end` | How a streamed response ended: `complete`, `upstream_error` if the connection to the provider failed, or `client_closed` if the client stopped reading. |
| `dropped` | An exchange whose error Retake dropped because a retry succeeded. It names the retry. See [Errors while recording](recording-errors.md). |
| `resource` | An uploaded file or message batch that an exchange created or deleted. See [Server-side resources](resources.md). |
| `footer` | The wrapped command's exit code and the test's outcome. |

A take without a footer is incomplete, and replay refuses it.

Some fields appear only in some takes:

- `allow_unscanned` in the header lists the media types recorded with `--allow-unscanned`,
  and `unscanned` in the footer lists every part stored without being scanned. See
  [Binary content](binary-content.md).
- `kept_errors` in the footer lists the errors the recording kept on purpose, for example
  with `expect_errors`.
- `refused` in the header says why Retake refused a recording. It appears only in the
  `.partial` file that a refused recording leaves.

Retake stores a JSON body as JSON. It stores other bodies as text, as multipart parts, or
as a reference to a blob file. Content that Retake can't scan is withheld: the take holds
only its hash and size. See [Binary content](binary-content.md).

## What a take contains

Retake replaces secrets in every record with placeholders such as
`<redacted:anthropic-api-key:1>`. See [Redaction](redaction.md).

A take holds nothing else about your machine, your user account, your repository or your
SDK. The model names are in the request and response bodies.

Content recorded with `--allow-unscanned` goes in blob files in `_blobs/`, next to the
takes. A take that uses blobs is then more than one file. See
[Blobs](binary-content.md#blobs).

## Schema

The JSON Schema
[`schema/take-v1.schema.json`](https://simdugas.github.io/retake/schema/take-v1.schema.json)
describes every record. Some rules cover more than one line, such as "header first, footer
last" and consistent exchange numbers.
[`schema/README.md`](https://github.com/simdugas/retake/blob/main/schema/README.md)
lists them.

## Example

This is `examples/refund/_main.take`, shortened:

```text
{"type":"header","format":1,"test_id":"_main","recorded_at":"2026-12-10T12:21:31.748Z","retake_version":"0.2.0"}
{"type":"request","exchange":0,"provider":"anthropic","method":"POST","path":"/v1/messages","headers":[["anthropic-version","2026-10-21"],["content-type","application/json"],["accept","*/*"]],"body":{"max_tokens":1024,"messages":[...],"model":"claude-haiku-5-5","tools":[...]}}
{"type":"response","exchange":0,"status":200,"headers":[["content-type","application/json"],["request-id","req_..."]],"body":{...}}
...
{"type":"footer","run_exit":0}
```
